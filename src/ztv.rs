//! The ZTV itself: reads the DEM, counts the turbines each cell sees, writes the counts.

use crate::request::{Settings, Turbine};
use terrio::crs::{SpatialRef, Transformer};
use terrio::raster::RasterData;
use terrio::{BandMetadata, RasterDataset, RasterWriteOptions};
use viewshed::{Earth, Mode, Observer, Terrain};

/// Cells with no height; a count never reaches it.
pub const NO_DATA: u16 = u16::MAX;

/// A DEM ready for line of sight: heights in metres, NaN where there are none.
pub struct Dem {
    heights: Vec<f64>,
    rows: usize,
    cols: usize,
    transform: [f64; 6],
    crs: SpatialRef,
}

/// How many turbines each cell sees, row by row, [`NO_DATA`] where the DEM has none.
pub struct Counts {
    pub tips: Vec<u16>,
    pub hubs: Option<Vec<u16>>,
}

impl Dem {
    pub fn open(path: &str) -> Result<Dem, String> {
        let data = terrio::open_raster(path).map_err(|e| format!("could not read the DEM: {e}"))?;
        Dem::from_dataset(&data)
    }

    pub fn from_dataset(data: &RasterDataset) -> Result<Dem, String> {
        let crs = data.crs();
        if crs.is_unknown() {
            return Err("the DEM has no coordinate system".into());
        }
        if crs.is_geographic() {
            return Err("the DEM is in degrees; project it to a system in metres first (its UTM zone or national grid)".into());
        }
        // Every axis, so a height axis in feet is refused too.
        if crs.axes().iter().any(|a| (a.unit_conversion_factor - 1.0).abs() > 1e-9) {
            return Err(format!("the DEM's system, {}, isn't in metres; convert it to one that is", crs.label()));
        }
        if data.complex || data.affine.is_some() {
            return Err("the DEM is rotated, south-up or not a grid of heights; warp it to a north-up grid first".into());
        }
        let band = data.band_metadata.first();
        let (scale, offset) = (band.and_then(|b| b.scale).unwrap_or(1.0), band.and_then(|b| b.offset).unwrap_or(0.0));
        let (r, nodata) = (&data.raster, data.band_nodata(1));
        let cells = r.rows * r.cols;
        let heights =
            r.data.iter_f64().take(cells).map(|v| if nodata == Some(v) || !v.is_finite() { f64::NAN } else { v * scale + offset });
        Ok(Dem { heights: heights.collect(), rows: r.rows, cols: r.cols, transform: data.geo_transform(), crs })
    }

    /// The turbines in the DEM's coordinates.
    pub fn place(&self, turbines: &[Turbine], from: &SpatialRef) -> Result<Vec<Turbine>, String> {
        if from.same_as(&self.crs) {
            return Ok(turbines.to_vec());
        }
        let to = Transformer::new(from, &self.crs).map_err(|e| format!("could not convert the turbines to the DEM's system: {e}"))?;
        let placed = turbines.iter().enumerate().map(|(i, t)| {
            let (x, y) = to.transform(t.x, t.y).map_err(|e| format!("turbine {}: could not convert to the DEM's system: {e}", i + 1))?;
            Ok(Turbine { x, y, ..t.clone() })
        });
        placed.collect()
    }

    /// Its size and system, for the log.
    pub fn describe(&self) -> String {
        format!("a DEM of {} by {} cells of {} m, {}", self.cols, self.rows, self.transform[1], self.crs.label())
    }

    pub fn cell_area(&self) -> f64 {
        (self.transform[1] * self.transform[5]).abs()
    }

    /// Whether every cell within `radius` of every turbine is on the DEM.
    pub fn covers(&self, turbines: &[Turbine], radius: f64) -> bool {
        let g = &self.transform;
        let (x1, y0) = (g[0] + g[1] * self.cols as f64, g[3] + g[5] * self.rows as f64);
        turbines.iter().all(|t| t.x - radius >= g[0] && t.x + radius <= x1 && t.y - radius >= y0 && t.y + radius <= g[3])
    }

    /// Counts the tips, and the hubs when the turbines have them. `progress(done, total)` is told
    /// of each viewshed (one a tip, one a hub), and stops the run by answering false.
    pub fn ztv(
        self,
        turbines: &[Turbine],
        s: &Settings,
        progress: &(dyn Fn(usize, usize) -> bool + Sync),
    ) -> Result<(Counts, RasterDataset), String> {
        let Dem { heights, rows, cols, transform, crs } = self;
        let empty: Vec<bool> = heights.iter().map(|z| z.is_nan()).collect();
        let terrain = Terrain::new(&heights, rows, cols, transform).map_err(|e| format!("the DEM can't be used: {e}"))?;
        drop(heights);
        let terrain = terrain.with_earth(Earth { curvature: true, refraction: s.refraction, ..Earth::default() });
        let hubs: Vec<Observer> = turbines.iter().filter_map(|t| t.hub.map(|h| Observer { x: t.x, y: t.y, height: h })).collect();
        let tips: Vec<Observer> = turbines.iter().map(|t| Observer { x: t.x, y: t.y, height: t.tip }).collect();
        let total = tips.len() + hubs.len();
        let count = |targets: &[Observer], before: usize| {
            let told = |done: usize, _: usize| progress(before + done, total);
            let counts = terrain.ztv(targets, s.eye_height, s.radius, Mode::Exact, &told).map_err(turbine_error)?;
            Ok::<_, String>(counts.iter().zip(&empty).map(|(&n, &e)| if e { NO_DATA } else { n as u16 }).collect::<Vec<u16>>())
        };
        let counts = Counts { tips: count(&tips, 0)?, hubs: if hubs.is_empty() { None } else { Some(count(&hubs, tips.len())?) } };
        let bands = 1 + usize::from(counts.hubs.is_some());
        let mut values = counts.tips.clone();
        values.extend(counts.hubs.iter().flatten());
        let out = terrio::dataset_from_array(RasterData::U16(values), bands, rows, cols, transform, &crs, Some(f64::from(NO_DATA)));
        Ok((counts, out.map_err(|e| format!("could not make the output raster: {e}"))?))
    }
}

/// The crate's error about a target, naming the turbine as the other messages do.
fn turbine_error(e: viewshed::Error) -> String {
    match e {
        viewshed::Error::Observer { index, error } => match *error {
            viewshed::Error::ObserverOutside => format!("turbine {} is outside the DEM", index + 1),
            viewshed::Error::ObserverOnNoData => format!("turbine {} stands where the DEM has no data", index + 1),
            other => format!("turbine {}: {other}", index + 1),
        },
        other => other.to_string(),
    }
}

/// Writes the counts as a compressed GeoTIFF, its bands named.
pub fn write(out: &RasterDataset, path: &str) -> Result<(), String> {
    let named = |name: &str| BandMetadata { description: Some(name.into()), ..BandMetadata::default() };
    let mut band_metadata = vec![named("Blade tips visible")];
    if out.band_count() > 1 {
        band_metadata.push(named("Hubs visible"));
    }
    let options =
        RasterWriteOptions { compression: Some("DEFLATE".into()), tile_size: Some(256), band_metadata, ..RasterWriteOptions::default() };
    terrio::write_raster_dataset(out, path, &options).map_err(|e| format!("could not write {path}: {e}"))
}

/// One line on a band: the area that sees at least one of `n`, and that sees them all.
pub fn summary(what: &str, counts: &[u16], n: usize, cell_area: f64) -> String {
    let with_data = counts.iter().filter(|&&c| c != NO_DATA).count();
    let any = counts.iter().filter(|&&c| c != NO_DATA && c > 0).count();
    let all = counts.iter().filter(|&&c| usize::from(c) == n).count();
    let km2 = |cells: usize| cells as f64 * cell_area / 1e6;
    let share = if with_data == 0 { 0.0 } else { 100.0 * any as f64 / with_data as f64 };
    format!("{what}: at least one is visible from {:.2} km² ({share:.1} % of the DEM), all {n} from {:.2} km².", km2(any), km2(all))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const N: usize = 61;
    const GT: [f64; 6] = [500_000.0, 10.0, 0.0, 6_000_610.0, 0.0, -10.0];

    /// Flat ground with a wall 20 m high along column 30.
    fn walled(nodata: Option<f64>, epsg: u32) -> RasterDataset {
        let mut z: Vec<f64> = (0..N * N).map(|i| if i % N == 30 { 20.0 } else { 0.0 }).collect();
        z[5] = -9999.0;
        terrio::dataset_from_array(RasterData::F64(z), 1, N, N, GT, &SpatialRef::from_epsg(epsg).unwrap(), nodata).unwrap()
    }

    /// At the centre of a cell.
    fn at(col: usize, row: usize, tip: f64, hub: Option<f64>) -> Turbine {
        Turbine { x: GT[0] + (col as f64 + 0.5) * 10.0, y: GT[3] - (row as f64 + 0.5) * 10.0, tip, hub }
    }

    const S: Settings = Settings { eye_height: 2.0, radius: None, refraction: 0.15 };

    #[test]
    fn a_wall_hides_a_low_hub_and_not_a_high_tip() {
        // Turbine at column 10, 200 m from the wall; row 30. Behind the wall at column 40 (100 m on),
        // an eye at 2 m sees over the 20 m wall what is above 2 + 18 * 3 = 56 m at the turbine.
        let dem = Dem::from_dataset(&walled(Some(-9999.0), 32630)).unwrap();
        let (c, out) = dem.ztv(&[at(10, 30, 60.0, Some(50.0)), at(10, 30, 50.0, Some(40.0))], &S, &|_, _| true).unwrap();
        let hubs = c.hubs.unwrap();
        assert_eq!((c.tips[30 * N + 40], hubs[30 * N + 40]), (1, 0));
        assert_eq!((c.tips[30 * N + 20], hubs[30 * N + 20]), (2, 2));
        assert_eq!((c.tips[5], hubs[5]), (NO_DATA, NO_DATA));
        assert_eq!(out.band_count(), 2);
    }

    #[test]
    fn a_radius_leaves_out_far_turbines() {
        let dem = Dem::from_dataset(&walled(Some(-9999.0), 32630)).unwrap();
        let t = [at(10, 30, 150.0, None)];
        assert!(dem.covers(&t, 100.0) && !dem.covers(&t, 110.0));
        let (c, _) = dem.ztv(&t, &Settings { radius: Some(100.0), ..S }, &|_, _| true).unwrap();
        assert_eq!((c.tips[30 * N + 20], c.tips[30 * N + 21]), (1, 0));
        assert!(c.hubs.is_none());
    }

    #[test]
    fn turbines_off_the_dem_are_named() {
        let run = |t: Turbine| {
            Dem::from_dataset(&walled(Some(-9999.0), 32630)).unwrap().ztv(&[at(1, 1, 150.0, None), t], &S, &|_, _| true).err().unwrap()
        };
        assert_eq!(run(at(70, 1, 150.0, None)), "turbine 2 is outside the DEM");
        assert_eq!(run(at(5, 0, 150.0, None)), "turbine 2 stands where the DEM has no data");
    }

    #[test]
    fn dems_not_in_metres_are_refused() {
        assert!(Dem::from_dataset(&walled(None, 4326)).err().unwrap().contains("degrees"));
        assert!(Dem::from_dataset(&walled(None, 2263)).err().unwrap().contains("isn't in metres"));
    }

    #[test]
    fn turbines_in_another_system_land_on_the_same_cell() {
        let dem = Dem::from_dataset(&walled(None, 32630)).unwrap();
        let utm = SpatialRef::from_epsg(32630).unwrap();
        let wgs = SpatialRef::from_epsg(4326).unwrap();
        let t = at(10, 30, 150.0, None);
        let (lon, lat) = Transformer::new(&utm, &wgs).unwrap().transform(t.x, t.y).unwrap();
        let back = dem.place(&[Turbine { x: lon, y: lat, ..t.clone() }], &wgs).unwrap();
        assert!((back[0].x - t.x).abs() < 1e-3 && (back[0].y - t.y).abs() < 1e-3);
        assert_eq!(dem.place(std::slice::from_ref(&t), &utm).unwrap(), [t]);
    }

    #[test]
    fn the_file_keeps_the_counts_the_grid_and_the_band_names() {
        let dem = Dem::from_dataset(&walled(Some(-9999.0), 32630)).unwrap();
        let (c, out) = dem.ztv(&[at(10, 30, 60.0, Some(50.0))], &S, &|_, _| true).unwrap();
        let path = std::env::temp_dir().join(format!("wind-farm-ztv-test-{}.tif", std::process::id()));
        write(&out, path.to_str().unwrap()).unwrap();
        let back = terrio::open_raster(path.to_str().unwrap()).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(back.geo_transform(), GT);
        assert_eq!((back.nodata(), back.crs().authority_code().as_deref()), (Some(65535.0), Some("EPSG:32630")));
        assert!(back.raster.data.iter_f64().take(N * N).eq(c.tips.iter().map(|&v| f64::from(v))));
        assert_eq!(back.band_metadata[1].description.as_deref(), Some("Hubs visible"));
    }

    #[test]
    fn the_summary_counts_cells_with_data() {
        assert_eq!(
            summary("Tips", &[0, 1, 2, NO_DATA], 2, 1e6),
            "Tips: at least one is visible from 2.00 km² (66.7 % of the DEM), all 2 from 1.00 km²."
        );
    }
}
