//! What a run asks for, read from a RustGIS request and checked.

use serde_json::Value;
use terrio::crs::SpatialRef;

/// One turbine, in the coordinates it was given in; heights in metres above the ground there.
#[derive(Debug, Clone, PartialEq)]
pub struct Turbine {
    pub x: f64,
    pub y: f64,
    pub tip: f64,
    pub hub: Option<f64>,
}

/// The settings beside the DEM and the turbines.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub eye_height: f64,
    /// Metres.
    pub radius: Option<f64>,
    pub refraction: f64,
}

/// A number parameter; absent, null and empty text are `None`.
fn number(params: &Value, name: &str) -> Result<Option<f64>, String> {
    let n = match params.get(name) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => return Ok(None),
        Some(Value::String(s)) => s.trim().parse().ok(),
        Some(v) => v.as_f64(),
    };
    n.filter(|n| n.is_finite()).map(Some).ok_or_else(|| format!("{name} must be a number"))
}

/// A text parameter; absent, null and empty text are `None`.
pub fn text<'a>(params: &'a Value, name: &str) -> Option<&'a str> {
    params.get(name).and_then(Value::as_str).filter(|s| !s.trim().is_empty())
}

pub fn required<'a>(params: &'a Value, name: &str) -> Result<&'a str, String> {
    text(params, name).ok_or_else(|| format!("{name} is required"))
}

pub fn settings(params: &Value) -> Result<Settings, String> {
    let eye_height = number(params, "eye_height")?.unwrap_or(2.0);
    if !(0.0..=1000.0).contains(&eye_height) {
        return Err("the viewer height must be from 0 to 1,000 m".into());
    }
    let radius = number(params, "radius_km")?.map(|km| km * 1000.0);
    if radius.is_some_and(|r| r <= 0.0) {
        return Err("the radius must be above 0 (leave it empty for no limit)".into());
    }
    let refraction = number(params, "refraction")?.unwrap_or(0.15);
    if !(0.0..1.0).contains(&refraction) {
        return Err("refraction must be from 0 to below 1".into());
    }
    Ok(Settings { eye_height, radius, refraction })
}

/// The system a FeatureCollection's coordinates are in: its `crs` member, or WGS 84 without one.
pub fn crs(collection: &Value) -> Result<SpatialRef, String> {
    let name = collection.pointer("/crs/properties/name").and_then(Value::as_str).unwrap_or("EPSG:4326");
    SpatialRef::parse(name).map_err(|e| format!("the turbines' coordinate system, {name}, isn't one this plugin can read: {e}"))
}

/// A height above the ground: over 0 and at most 1,000 m, so that a field in feet or centimetres,
/// or one that isn't a height, is noticed.
fn height(what: &str, turbine: usize, h: f64) -> Result<f64, String> {
    if h > 0.0 && h <= 1000.0 {
        Ok(h)
    } else {
        Err(format!("turbine {turbine}: a {what} height of {h} m isn't above 0 and at most 1,000 m"))
    }
}

/// The turbines of a FeatureCollection of points, with their heights. Turbines are numbered from
/// 1 in the order given, as messages name them.
pub fn turbines(collection: &Value, params: &Value) -> Result<Vec<Turbine>, String> {
    let features = collection.get("features").and_then(Value::as_array).ok_or("the turbine layer has no features")?;
    let (tip_height, tip_field) = (number(params, "tip_height")?.unwrap_or(150.0), text(params, "tip_field"));
    let (hub_height, hub_field) = (number(params, "hub_height")?, text(params, "hub_field"));
    let mut out = Vec::new();
    for feature in features {
        let points: Vec<&Value> = match feature.pointer("/geometry/type").and_then(Value::as_str) {
            Some("Point") => feature.pointer("/geometry/coordinates").into_iter().collect(),
            Some("MultiPoint") => feature.pointer("/geometry/coordinates").and_then(Value::as_array).into_iter().flatten().collect(),
            None => return Err(format!("turbine {} has no location", out.len() + 1)),
            Some(other) => return Err(format!("the turbine layer holds a {other}; it must hold points")),
        };
        for point in points {
            let n = out.len() + 1;
            let at = |i: usize| point.get(i).and_then(Value::as_f64).filter(|v| v.is_finite());
            let (Some(x), Some(y)) = (at(0), at(1)) else { return Err(format!("turbine {n} has no location")) };
            // A field picked but empty for a turbine is an error, not the single height silently.
            let of = |field: &str| {
                let value = feature.get("properties").and_then(|p| p.get(field));
                let parsed = value.and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())));
                parsed.ok_or_else(|| format!("turbine {n} has no number in the field {field}"))
            };
            let tip = height("blade tip", n, tip_field.map_or(Ok(tip_height), of)?)?;
            let hub = hub_field.map(of).transpose()?.or(hub_height).map(|h| height("hub", n, h)).transpose()?;
            if hub.is_some_and(|h| h > tip) {
                return Err(format!("turbine {n}: its hub is higher than its blade tip"));
            }
            out.push(Turbine { x, y, tip, hub });
        }
    }
    match out.len() {
        0 => Err("the turbine layer has no points".into()),
        n if n >= usize::from(u16::MAX) => Err(format!("{n} turbines are too many: the counts hold at most 65,534")),
        _ => Ok(out),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn farm() -> Value {
        json!({"features": [
            {"properties": {"tip": 180, "hub": "110"}, "geometry": {"type": "Point", "coordinates": [1, 2]}},
            {"properties": {"tip": 200, "hub": null}, "geometry": {"type": "MultiPoint", "coordinates": [[3, 4], [5, 6, 70]]}}
        ]})
    }

    #[test]
    fn heights_come_from_the_field_or_the_number() {
        let t = turbines(&farm(), &json!({"tip_field": "tip", "hub_height": 90})).unwrap();
        assert_eq!(
            t.iter().map(|t| (t.x, t.y, t.tip, t.hub)).collect::<Vec<_>>(),
            [(1.0, 2.0, 180.0, Some(90.0)), (3.0, 4.0, 200.0, Some(90.0)), (5.0, 6.0, 200.0, Some(90.0))]
        );
        let t = turbines(&farm(), &json!({})).unwrap();
        assert!(t.iter().all(|t| t.tip == 150.0 && t.hub.is_none()));
    }

    #[test]
    fn a_missing_or_impossible_height_is_refused_by_turbine() {
        let e = |p: Value| turbines(&farm(), &p).unwrap_err();
        assert!(e(json!({"hub_field": "hub"})).contains("turbine 2 has no number in the field hub"));
        assert!(e(json!({"tip_height": 0})).contains("turbine 1"));
        assert!(e(json!({"tip_height": 15000})).contains("at most 1,000 m"));
        assert!(e(json!({"tip_height": 100, "hub_height": 120})).contains("higher than its blade tip"));
    }

    #[test]
    fn layers_without_points_are_refused() {
        assert!(turbines(&json!({"features": []}), &json!({})).is_err());
        let line = json!({"features": [{"geometry": {"type": "LineString", "coordinates": [[0, 0], [1, 1]]}}]});
        assert!(turbines(&line, &json!({})).unwrap_err().contains("LineString"));
        assert!(turbines(&json!({"features": [{"geometry": null}]}), &json!({})).is_err());
    }

    #[test]
    fn settings_have_defaults_and_limits() {
        let d = settings(&json!({"radius_km": "", "eye_height": null})).unwrap();
        assert_eq!(d, Settings { eye_height: 2.0, radius: None, refraction: 0.15 });
        assert_eq!(settings(&json!({"radius_km": 35})).unwrap().radius, Some(35_000.0));
        for bad in [json!({"radius_km": 0}), json!({"eye_height": -1}), json!({"refraction": 1}), json!({"eye_height": "tall"})] {
            assert!(settings(&bad).is_err(), "{bad}");
        }
    }
}
