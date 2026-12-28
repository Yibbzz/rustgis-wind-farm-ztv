//! Runs the built program as RustGIS does: one request, JSON lines both ways.
#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use terrio::raster::RasterData;

const N: usize = 41;
const GT: [f64; 6] = [400_000.0, 50.0, 0.0, 5_800_000.0, 0.0, -50.0];

/// A folder of one test's own.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("wind-farm-ztv-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().into()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Flat ground, a DEM file in UTM zone 31N.
fn dem(path: &str) {
    let crs = terrio::crs::SpatialRef::from_epsg(32631).unwrap();
    let data = terrio::dataset_from_array(RasterData::F32(vec![10.0; N * N]), 1, N, N, GT, &crs, None).unwrap();
    terrio::write_raster_dataset(&data, path, &terrio::RasterWriteOptions::default()).unwrap();
}

/// Two turbines on that DEM, in its system.
fn farm() -> Value {
    let point = |x: f64, y: f64| json!({"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [x, y]}});
    json!({"type": "FeatureCollection", "crs": {"type": "name", "properties": {"name": "EPSG:32631"}},
        "features": [point(400_525.0, 5_799_475.0), point(401_025.0, 5_798_975.0)]})
}

/// Sends the request, answers each host call with `host`, and gives every line back.
fn invoke(request: &str, mut host: impl FnMut(&str, &Value) -> Value) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_plugin")).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let _ = writeln!(stdin, "{request}");
    let mut lines = Vec::new();
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let line: Value = serde_json::from_str(&line.unwrap()).unwrap();
        if let Some(call) = line.get("call") {
            writeln!(stdin, "{}", host(call["op"].as_str().unwrap(), &call["params"])).unwrap();
        }
        lines.push(line);
    }
    assert!(child.wait().unwrap().success());
    lines
}

fn no_host(op: &str, _: &Value) -> Value {
    unreachable!("a tool can't call the host, and called {op}")
}

#[test]
fn the_tool_writes_the_ztv_without_host_calls() {
    let folder = Folder::new("tool");
    let (dem_path, output) = (folder.path("dem.tif"), folder.path("ztv.tif"));
    dem(&dem_path);
    let request = json!({"abi": 1, "kind": "tool", "id": "ztv", "layers": {"Farm": farm()},
        "params": {"turbines": "Farm", "dem": dem_path, "output": output, "hub_height": 90}});
    let lines = invoke(&request.to_string(), no_host);
    let messages = lines.last().unwrap()["ok"]["messages"].to_string();
    assert!(messages.contains("all 2 from 4.20 km²"), "{messages}");
    assert!(lines.contains(&json!({"progress": "Viewshed 4 of 4"})));
    let ztv = terrio::open_raster(&output).unwrap();
    // The same run, told to write over the DEM.
    let mut over = request.clone();
    over["params"]["output"] = over["params"]["dem"].clone();
    assert!(invoke(&over.to_string(), no_host)[0]["error"].as_str().unwrap().contains("the DEM itself"));
    assert_eq!((ztv.band_count(), ztv.geo_transform()), (2, GT));
    assert!(ztv.raster.data.iter_f64().all(|n| n == 2.0));
}

#[test]
fn the_command_adds_and_styles_the_result_and_clears_up() {
    let folder = Folder::new("command");
    let output = folder.path("ztv.tif");
    let (mut copy, mut ops) = (String::new(), Vec::new());
    let request = json!({"abi": 1, "kind": "command", "id": "ztv", "params": {"dem": "DEM", "turbines": "Farm", "output": output}});
    let lines = invoke(&request.to_string(), |op, params| {
        ops.push(op.to_string());
        match op {
            "host.layers" => json!({"ok": [{"id": 1, "name": "Farm", "selected": 2}]}),
            "host.features" => {
                assert_eq!(params["selected"], true);
                json!({"ok": farm()})
            }
            "share.exportRaster" => {
                copy = params["path"].as_str().unwrap().into();
                dem(&copy);
                json!({"ok": null})
            }
            "layer.addData" => {
                assert!(Path::new(params["path"].as_str().unwrap()).is_file());
                json!({"ok": {"layer": 7}})
            }
            "layer.transparency" | "layer.classStyle" => json!({"ok": null}),
            _ => {
                assert_eq!((&params["layer"], &params["breaks"]), (&json!(7), &json!([0, 1, 2])));
                json!({"ok": null})
            }
        }
    });
    assert_eq!(
        ops,
        [
            "host.layers",
            "host.features",
            "share.exportRaster",
            "layer.addData",
            "raster.symbology",
            "layer.classStyle",
            "layer.classStyle",
            "layer.classStyle",
            "layer.transparency"
        ]
    );
    assert_eq!(lines.last().unwrap()["ok"]["layer"], 7);
    assert!(!Path::new(&copy).parent().unwrap().exists());
}

#[test]
fn a_host_error_ends_the_command() {
    let request = json!({"abi": 1, "kind": "command", "id": "ztv", "params": {"dem": 1, "turbines": 2, "output": "x.tif"}});
    let lines = invoke(&request.to_string(), |_, _| json!({"error": "permission denied"}));
    assert_eq!(lines.len(), 2);
    assert_eq!(lines.last(), Some(&json!({"error": "permission denied"})));
}

#[test]
fn malformed_requests_are_answered_with_one_error() {
    for input in [
        "garbage",
        "[]",
        "{}",
        "{\"abi\":2,\"kind\":\"command\",\"id\":\"ztv\"}",
        "{\"abi\":1,\"kind\":\"command\",\"id\":\"missing\"}",
        "{\"abi\":1,\"kind\":\"command\",\"id\":\"ztv\"}",
        "{\"abi\":1,\"kind\":\"tool\",\"id\":\"ztv\",\"params\":{}}",
        "{\"abi\":1,\"kind\":\"tool\",\"id\":\"ztv\",\"params\":{\"turbines\":\"Gone\",\"dem\":\"a\",\"output\":\"b\"}}",
    ] {
        let lines = invoke(input, no_host);
        assert_eq!(lines.len(), 1, "{input}");
        assert!(lines[0].get("error").is_some(), "{input}");
    }
}
