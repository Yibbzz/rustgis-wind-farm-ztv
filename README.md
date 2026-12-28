# Wind Farm ZTV

A [RustGIS](https://github.com/opengeos/RustGIS) plugin that maps the zone of theoretical visibility (ZTV) of a wind farm: how many of its blade tips, and optionally its hubs, can be seen from each cell of a DEM.

Turbines and a DEM go in; a GeoTIFF of counts comes out.

| Before | After |
|---|---|
| ![Shaded hills with 36 turbines on them](docs/before.png) | ![The same hills coloured by how many turbines can be seen](docs/after.png) |

Braes of Doune wind farm, Scotland, on a DEM of 840 by 840 cells of 50 m. Yellow sees 30 to 36 of the 36 turbines, dark purple sees none. Run with a tip height of 150 m, the default, which is an example and not the height of the real turbines. Turbine positions © [OpenStreetMap](https://www.openstreetmap.org/copyright) contributors. Contains OS data © Crown copyright and database right 2026.

## Two ways to run it

| | Input DEM | Result | Use it for |
|---|---|---|---|
| **Wind Farm ZTV (large areas)** tool (Plugins tab or Geoprocessing) | a GeoTIFF file | a GeoTIFF you then add to the map | any size: it runs in the background, with progress and Cancel |
| **Wind Farm ZTV** button (Plugins tab) | a raster layer on the map | a GeoTIFF, added to the map, coloured, with a legend in numbers of turbines | smaller areas: RustGIS stops a plugin command after 2 minutes, and its window waits meanwhile |

## Settings

| Setting | Default | |
|---|---|---|
| Blade tip height | 150 m | above the ground at the turbine, or from a field of the turbine layer |
| Hub height | none | when given, a second band counts the hubs; also from a field |
| Viewer height | 2 m | above the ground |
| Radius | no limit | km; a turbine farther than this from a cell isn't counted there |
| Refraction | 0.15 | the share of the earth's curvature that refraction cancels |

The viewer height and refraction defaults are those of NatureScot's guidance, [Visual Representation of Wind Farms](https://www.nature.scot/visual-representation-wind-farms-guidance) (version 2.2). Its height correction is `c² (1 - 2k) / 2r` with `k = 0.075`, so **enter 2k here, not k**. The earth's curvature is always included.

## What the DEM and turbines need

- The DEM must be a north-up GeoTIFF in a projected system in metres, with square cells and heights in metres. A DEM in degrees or feet is refused.
- Turbines are points. In another coordinate system than the DEM's they are converted to it. Give them in the DEM's own system where you can: a conversion between datums, such as WGS 84 to the British National Grid, can move them by some metres.
- A turbine outside the DEM, or where it has no data, stops the run and is named by its number in the layer.
- The DEM must hold all the ground between each cell and each turbine; beyond its edge there is no result.
- If any turbines are selected, only those are used.

## How visibility is decided

Lines of sight come from the [`viewshed`](https://crates.io/crates/viewshed) crate. The ground is the bilinear surface through the DEM's cell centres, and each line of sight is tested against that surface everywhere along its length, not at sample points. Each cell's answer is for a viewer at its centre.

The result is theoretical visibility over the DEM given. On a bare-ground terrain model, trees and buildings hide nothing. It doesn't include haze, and it can be no better than the DEM.

The output holds 16-bit counts, with 65535 where the DEM has no data.

## Install

Process plugins run on the desktop and in `rustgis-cli`, not in the web app, and they are not sandboxed. This one reads the DEM and turbines, writes the output you name, and uses a temporary folder for the button's copy of the DEM layer. It doesn't use the network.

To build it yourself (Rust, and Python 3.11 or later for the script):

```sh
python scripts/package.py
```

Then add `dist/wind-farm-ztv` with **Plugins > Plugin Manager > Settings > Add Plugin Folder**, or run it without the window:

```sh
rustgis-cli run --no-plugins --plugin dist/wind-farm-ztv \
  --cmd 'layer.addData={"path":"turbines.geojson"}' \
  --cmd 'gp.run={"tool":"plugin:wind-farm-ztv/ztv","params":{"turbines":"turbines","dem":"/data/dem.tif","output":"/data/ztv.tif","tip_height":180,"hub_height":110,"radius_km":35}}'
```

## Tests

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python -m unittest discover -s tests -p 'test_*.py'
python scripts/smoke.py --cli /path/to/rustgis-cli --strict
```

## Licence

MIT. Built from the [RustGIS Rust process plugin template](https://github.com/opengeos/rustgis-rust-process-plugin-template).
