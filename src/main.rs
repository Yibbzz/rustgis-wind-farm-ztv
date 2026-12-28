//! Wind Farm ZTV: a RustGIS process plugin. The tool reads a DEM file and runs in the background;
//! the command takes a raster layer and adds the result to the map.

mod protocol;
mod request;
mod ztv;

use protocol::Connection;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use terrio::RasterDataset;
use ztv::{Counts, Dem};

/// Runs the ZTV on a thread of its own and passes its progress on, at most a few times a second.
fn count<R: BufRead, W: Write>(
    host: &mut Connection<R, W>,
    dem: Dem,
    turbines: &[request::Turbine],
    settings: &request::Settings,
) -> Result<(Counts, RasterDataset), String> {
    let (tell, told) = mpsc::channel::<(usize, usize)>();
    std::thread::scope(|scope| {
        let run = scope.spawn(move || {
            // The sender goes with this closure, so the loop below ends when the run does. When
            // RustGIS has gone, the loop ends first, and the next send stops the run.
            dem.ztv(turbines, settings, &|done, total| tell.send((done, total)).is_ok())
        });
        let mut last: Option<Instant> = None;
        for (done, total) in told {
            if last.is_none_or(|t| t.elapsed() > Duration::from_millis(250)) || done == total {
                host.progress(&format!("Viewshed {done} of {total}"))?;
                last = Some(Instant::now());
            }
        }
        run.join().map_err(|_| "the calculation failed unexpectedly".to_string())?
    })
}

/// Whether both paths lead to one file that exists.
fn same_file(a: &str, b: &str) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// The reader's warning about an inexact datum conversion, said as what to do about it.
fn plain(warning: String) -> String {
    if warning.contains("missing grid") || warning.contains("ballpark") {
        return "The turbines were converted to the DEM's system without its precise datum grid, so they may be some metres off. To avoid that, save the turbine layer in the DEM's own system first.".into();
    }
    warning
}

/// From a DEM file and a collection of turbines to a GeoTIFF; answers the run's messages.
fn make<R: BufRead, W: Write>(
    host: &mut Connection<R, W>,
    dem: &str,
    turbines: &Value,
    params: &Value,
    output: &str,
) -> Result<Vec<String>, String> {
    let settings = request::settings(params)?;
    let from = request::crs(turbines)?;
    let turbines = request::turbines(turbines, params)?;
    if same_file(dem, output) {
        return Err("the output is the DEM itself; choose another file".into());
    }
    host.progress("Reading the DEM")?;
    let dem = Dem::open(dem)?;
    let turbines = dem.place(&turbines, &from)?;
    let mut messages: Vec<String> = terrio::warnings::take().into_iter().map(plain).collect();
    if settings.radius.is_some_and(|r| !dem.covers(&turbines, r)) {
        messages.push("The radius reaches past the DEM: the ZTV stops at its edge.".into());
    }
    host.log(&format!("{} turbines on {}.", turbines.len(), dem.describe()))?;
    let cell_area = dem.cell_area();
    let (counts, raster) = count(host, dem, &turbines, &settings)?;
    host.progress("Writing the GeoTIFF")?;
    ztv::write(&raster, output)?;
    messages.push(ztv::summary("Blade tips", &counts.tips, turbines.len(), cell_area));
    if let Some(hubs) = &counts.hubs {
        messages.push(ztv::summary("Hubs", hubs, turbines.len(), cell_area));
    }
    Ok(messages)
}

/// A folder of this run's own for the DEM layer's copy, removed with it.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Scratch, String> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("wind-farm-ztv-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&dir).map_err(|e| format!("could not make a temporary folder: {e}"))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The class limits the result is drawn with: 0, then up to five even classes to `n`.
fn breaks(n: usize) -> Vec<usize> {
    let classes = n.min(5);
    std::iter::once(0).chain((1..=classes).map(|i| (n * i).div_ceil(classes))).collect()
}

/// What the legend calls those classes, as whole numbers of turbines.
fn labels(breaks: &[usize]) -> Vec<String> {
    let ranges = breaks.windows(2).map(|w| if w[0] + 1 == w[1] { w[1].to_string() } else { format!("{} to {}", w[0] + 1, w[1]) });
    std::iter::once("None visible".to_string()).chain(ranges).collect()
}

/// Dispatch one ABI request.
fn handle<R: BufRead, W: Write>(request: &Value, host: &mut Connection<R, W>) -> Result<Value, String> {
    if request.get("abi").and_then(Value::as_u64) != Some(1) {
        return Err("request needs ABI version 1".into());
    }
    let kind = request.get("kind").and_then(Value::as_str).ok_or("request needs kind")?;
    let id = request.get("id").and_then(Value::as_str).ok_or("request needs id")?;
    let params = request.get("params").unwrap_or(&Value::Null);
    match (kind, id) {
        ("tool", "ztv") => {
            let layer = request::required(params, "turbines")?;
            let turbines = request.get("layers").and_then(|l| l.get(layer)).ok_or("the turbine layer wasn't supplied")?;
            let output = request::required(params, "output")?;
            let mut messages = make(host, request::required(params, "dem")?, turbines, params, output)?;
            messages.push(format!("Wrote {output}. Add it to the map to see it."));
            Ok(json!({"layers": [], "messages": messages}))
        }
        ("command", "ztv") => {
            let (dem, layer) = (
                params.get("dem").filter(|v| !v.is_null()).ok_or("dem is required")?,
                params.get("turbines").filter(|v| !v.is_null()).ok_or("turbines is required")?,
            );
            let output = request::required(params, "output")?;
            let layers = host.call("host.layers", json!({}))?;
            let is = |l: &Value| l.get("name") == Some(layer) || l.get("id") == Some(layer);
            let selected = layers
                .as_array()
                .into_iter()
                .flatten()
                .find(|l| is(l))
                .and_then(|l| l.get("selected"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let turbines = host.call("host.features", json!({"layer": layer, "crs": "layer", "selected": selected > 0}))?;
            let scratch = Scratch::new()?;
            let copy = scratch.0.join("dem.tif");
            let copy = copy.to_str().ok_or("the temporary folder's name isn't text")?;
            host.call("share.exportRaster", json!({"layer": dem, "path": copy, "band": 1}))?;
            let messages = make(host, copy, &turbines, params, output)?;
            let added = host.call("layer.addData", json!({"path": output, "name": "Wind Farm ZTV"}))?;
            let n = request::turbines(&turbines, params)?.len();
            let added = added.get("layer").cloned().unwrap_or(Value::Null);
            host.call(
                "raster.symbology",
                json!({"layer": added, "type": "classify", "band": 1, "method": "manual", "breaks": breaks(n), "ramp": "viridis"}),
            )?;
            for (index, label) in labels(&breaks(n)).iter().enumerate() {
                host.call("layer.classStyle", json!({"layer": added, "index": index, "label": label}))?;
            }
            // So the ground and the turbines show through.
            host.call("layer.transparency", json!({"layer": added, "value": 40}))?;
            Ok(json!({"layer": added, "report": messages.join("\n")}))
        }
        _ => Err(format!("unknown {kind} '{id}'")),
    }
}

/// Serve a single invocation, reporting input and application errors over the protocol.
fn serve<R: BufRead, W: Write>(mut host: Connection<R, W>) -> Result<(), String> {
    let result = host.read().and_then(|request| handle(&request, &mut host));
    host.finish(result)
}

fn main() {
    let (input, output) = (io::stdin(), io::stdout());
    if let Err(error) = serve(Connection::new(input.lock(), output.lock())) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::{breaks, labels, plain};

    #[test]
    fn the_legend_counts_turbines() {
        assert_eq!(labels(&breaks(36)), ["None visible", "1 to 8", "9 to 15", "16 to 22", "23 to 29", "30 to 36"]);
        assert_eq!(labels(&breaks(2)), ["None visible", "1", "2"]);
    }

    #[test]
    fn an_inexact_datum_conversion_is_explained() {
        assert!(plain("best coordinate operation needs a missing grid (x.tif)".into()).contains("some metres off"));
        assert_eq!(plain("other".into()), "other");
    }

    #[test]
    fn classes_start_at_none_and_end_at_all() {
        assert_eq!(breaks(1), [0, 1]);
        assert_eq!(breaks(3), [0, 1, 2, 3]);
        assert_eq!(breaks(12), [0, 3, 5, 8, 10, 12]);
    }
}
