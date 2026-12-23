use crate::components::{read_props, Transform};
use crate::package::Package;
use crate::properties::{prop_bool, PropValue, Properties};
use crate::skeletal_mesh::{convert_vector, UNIT_SCALE};
use crate::texture::{is_texture_class, read_texture_layers};
use serde::Serialize;
use std::f32::consts::PI;

pub const DEFAULT_CHANNELS: u8 = 1;
const CHANNEL_FIELDS: [&str; 3] = ["bChannel0", "bChannel1", "bChannel2"];
const UNITLESS_PER_CANDELA: f32 = 625.0;
const MAX_CONE: f32 = 89.0;
const MIN_CONE_GAP: f32 = 1e-3;
const SKY_STEPS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LightKind {
    Directional,
    Point,
    Spot,
    Sky,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Sky {
    pub up: [f32; 3],
    pub side: [f32; 3],
    pub down: [f32; 3],
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LevelLight {
    pub kind: LightKind,
    pub position: [f32; 3],
    pub direction: [f32; 3],
    pub color: [f32; 3],
    pub range: f32,
    pub exponent: f32,
    pub cone: [f32; 2],
    pub channels: u8,
    pub sky: Option<Sky>,
    #[serde(skip)]
    pub cubemap: Option<String>,
    #[serde(skip)]
    pub ground: Option<[f32; 3]>,
}

pub fn light_kind(class: &str) -> Option<LightKind> {
    match class {
        "DirectionalLightComponent" => Some(LightKind::Directional),
        "PointLightComponent" => Some(LightKind::Point),
        "SpotLightComponent" => Some(LightKind::Spot),
        "SkyLightComponent" => Some(LightKind::Sky),
        _ => None,
    }
}

pub(crate) fn read_channels(props: &Properties) -> Option<u8> {
    let Some(PropValue::Struct(fields)) = props.get("LightingChannels") else { return None };
    let bit = |(i, name): (usize, &&str)| match fields.get(*name) {
        Some(PropValue::Bool(on)) => u8::from(*on) << i,
        _ => DEFAULT_CHANNELS & (1 << i),
    };
    Some(CHANNEL_FIELDS.iter().enumerate().map(bit).sum())
}

fn to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn kelvin_to_rgb(kelvin: f32) -> [f32; 3] {
    let t = kelvin.clamp(1000.0, 15000.0);
    let u = (0.860_117_8 + 1.541_18e-4 * t + 1.286_412_1e-7 * t * t) / (1.0 + 8.424_202e-4 * t + 7.081_452e-7 * t * t);
    let v = (0.317_398_73 + 4.228_062_5e-5 * t + 4.204_817e-8 * t * t) / (1.0 - 2.897_418_2e-5 * t + 1.614_560_5e-7 * t * t);
    let scale = 2.0 * u - 8.0 * v + 4.0;
    let (x, y) = (3.0 * u / scale, 2.0 * v / scale);
    let (x, z) = (x / y, (1.0 - x - y) / y);
    [
        3.240_454_2 * x - 1.537_138_5 - 0.498_531_4 * z,
        -0.969_266 * x + 1.876_010_8 + 0.041_556 * z,
        0.055_643_4 * x - 0.204_025_9 + 1.057_225_2 * z,
    ]
    .map(|c| c.max(0.0))
}

pub(crate) fn read_light(kind: LightKind, chain: &[Properties], place: &Transform) -> Option<LevelLight> {
    let find = |name: &str| chain.iter().find_map(|props| props.get(name));
    let float = |name: &str, default: f32| match find(name) {
        Some(PropValue::Float(v)) => *v,
        Some(PropValue::Int(v)) => *v as f32,
        _ => default,
    };
    let flag = |name: &str, default: bool| if let Some(PropValue::Bool(v)) = find(name) { *v } else { default };
    let color = |name: &str| if let Some(PropValue::Color([r, g, b, _])) = find(name) { Some([*r, *g, *b]) } else { None };
    let default_intensity = match kind {
        LightKind::Directional => 10.0,
        LightKind::Sky => 1.0,
        LightKind::Point | LightKind::Spot => 5000.0,
    };
    let intensity = float("Intensity", default_intensity);
    if !flag("bAffectsWorld", true) || intensity <= 0.0 {
        return None;
    }
    let is_local = matches!(kind, LightKind::Point | LightKind::Spot);
    let inverse_square = flag("bUseInverseSquaredFalloff", true);
    let outer = float("OuterConeAngle", 44.0).clamp(1.0, MAX_CONE).to_radians().cos();
    let inner = float("InnerConeAngle", 0.0).clamp(0.0, MAX_CONE).to_radians().cos().max(outer + MIN_CONE_GAP);
    let unit = if let Some(PropValue::Name(unit)) = find("IntensityUnits") { unit.as_str() } else { "" };
    let strength = if !is_local || !inverse_square || unit.ends_with("Candelas") {
        intensity
    } else if unit.ends_with("Lumens") {
        intensity / if kind == LightKind::Spot { 2.0 * PI * (1.0 - outer) } else { 4.0 * PI }
    } else {
        intensity / UNITLESS_PER_CANDELA
    };
    let shared = if kind == LightKind::Sky { strength } else { strength / PI };
    let warmth = if flag("bUseTemperature", false) { kelvin_to_rgb(float("Temperature", 6500.0)) } else { [1.0; 3] };
    let tint = color("LightColor").unwrap_or([1.0; 3]).map(to_linear);
    Some(LevelLight {
        kind,
        position: place.translation,
        direction: Transform { rotation: place.rotation, ..Transform::IDENTITY }.point(convert_vector(1.0, 0.0, 0.0)),
        color: std::array::from_fn(|i| tint[i] * warmth[i] * shared),
        range: if is_local { float("AttenuationRadius", 1000.0).max(1.0) * UNIT_SCALE } else { 0.0 },
        exponent: if is_local && !inverse_square { float("LightFalloffExponent", 8.0) } else { 0.0 },
        cone: if kind == LightKind::Spot { [outer, 1.0 / (inner - outer)] } else { [0.0; 2] },
        channels: chain.iter().find_map(read_channels).unwrap_or(DEFAULT_CHANNELS),
        sky: None,
        cubemap: None,
        ground: flag("bLowerHemisphereIsBlack", true).then(|| color("LowerHemisphereColor").unwrap_or_default()),
    })
}

fn face_direction(face: usize, s: f32, t: f32) -> [f32; 3] {
    match face {
        0 => [1.0, -t, -s],
        1 => [-1.0, -t, s],
        2 => [s, 1.0, t],
        3 => [s, -1.0, -t],
        4 => [s, -t, 1.0],
        _ => [-s, -t, -1.0],
    }
}

fn gather_sky(ground: Option<[f32; 3]>, radiance: impl Fn(usize, f32, f32) -> [f32; 3]) -> Sky {
    let mut sums = [[0f32; 3]; 3];
    let mut weights = [0f32; 3];
    let at = |i: usize| (i as f32 + 0.5) / SKY_STEPS as f32;
    for face in 0..6 {
        for cell in 0..SKY_STEPS * SKY_STEPS {
            let (u, v) = (at(cell % SKY_STEPS), at(cell / SKY_STEPS));
            let direction = face_direction(face, u * 2.0 - 1.0, v * 2.0 - 1.0);
            let square: f32 = direction.iter().map(|c| c * c).sum();
            let height = direction[2] / square.sqrt();
            let area = square.powf(-1.5);
            let light = ground.filter(|_| height < 0.0).unwrap_or_else(|| radiance(face, u, v));
            for (k, share) in [height.max(0.0), (1.0 - height * height).max(0.0).sqrt(), (-height).max(0.0)].into_iter().enumerate() {
                weights[k] += share * area;
                (0..3).for_each(|c| sums[k][c] += light[c] * share * area);
            }
        }
    }
    let [up, side, down] = std::array::from_fn(|k| sums[k].map(|v| v / weights[k]));
    Sky { up, side, down }
}

pub(crate) fn read_sky(cubemap: Option<&Package>, ground: Option<[f32; 3]>) -> Sky {
    let cube = cubemap.and_then(|pkg| {
        let export = pkg.exports.iter().find(|e| pkg.export_class_name(e).is_some_and(is_texture_class))?;
        let layers = read_texture_layers(pkg, export).ok().filter(|l| l.cube && l.images.len() == 6)?;
        let is_float = layers.format == "PF_BC6H" || layers.format.contains("Float") || layers.format.contains("32F");
        let props = read_props(pkg, export).unwrap_or_default();
        Some((layers, !is_float && (!props.contains_key("SRGB") || prop_bool(&props, "SRGB"))))
    });
    let Some((layers, encoded)) = cube else { return gather_sky(ground, |_, _, _| [1.0; 3]) };
    gather_sky(ground, |face, u, v| {
        let (x, y) = ((u * layers.width as f32) as usize, (v * layers.height as f32) as usize);
        let at = (y * layers.width + x) * 4;
        std::array::from_fn(|c| {
            let value = f32::from(layers.images[face][at + c]) / 255.0;
            if encoded { to_linear(value) } else { value }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &[f32], b: &[f32], by: f32) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < by)
    }

    fn props(values: &[(&str, PropValue)]) -> Properties {
        values.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    fn light(kind: LightKind, values: &[(&str, PropValue)]) -> Option<LevelLight> {
        read_light(kind, &[props(values)], &Transform::IDENTITY)
    }

    #[test]
    fn intensities_share_one_scale() {
        let unit = |name: &str| ("IntensityUnits", PropValue::Name(format!("ELightUnits::{name}")));
        let red = |kind, values: &[(&str, PropValue)]| light(kind, values).unwrap().color[0] * PI;
        assert!((red(LightKind::Directional, &[("Intensity", PropValue::Float(3.0))]) - 3.0).abs() < 1e-4);
        assert!((red(LightKind::Point, &[]) - 8.0).abs() < 1e-4);
        assert!((red(LightKind::Point, &[("Intensity", PropValue::Float(15.0)), unit("Candelas")]) - 15.0).abs() < 1e-4);
        assert!((red(LightKind::Point, &[("Intensity", PropValue::Float(4.0 * PI)), unit("Lumens")]) - 1.0).abs() < 1e-4);
        let plain = [("Intensity", PropValue::Float(3.0)), ("bUseInverseSquaredFalloff", PropValue::Bool(false))];
        let found = light(LightKind::Point, &plain).unwrap();
        assert!((found.color[0] * PI - 3.0).abs() < 1e-4 && found.exponent == 8.0);
    }

    #[test]
    fn nearer_properties_win_over_archetypes() {
        let own = props(&[("AttenuationRadius", PropValue::Float(250.0))]);
        let base = props(&[("AttenuationRadius", PropValue::Float(900.0)), ("OuterConeAngle", PropValue::Float(60.0))]);
        let found = read_light(LightKind::Spot, &[own, base], &Transform::IDENTITY).unwrap();
        assert!((found.range - 2.5).abs() < 1e-5 && (found.cone[0] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn dark_or_disabled_lights_are_dropped() {
        assert!(light(LightKind::Point, &[("Intensity", PropValue::Float(0.0))]).is_none());
        assert!(light(LightKind::Point, &[("bAffectsWorld", PropValue::Bool(false))]).is_none());
    }

    #[test]
    fn channels_fall_back_to_the_first() {
        let channels = |fields: &[(&str, PropValue)]| read_channels(&props(&[("LightingChannels", PropValue::Struct(props(fields)))]));
        assert_eq!(channels(&[("bChannel1", PropValue::Bool(true))]), Some(3));
        assert_eq!(channels(&[("bChannel0", PropValue::Bool(false)), ("bChannel1", PropValue::Bool(true))]), Some(2));
        assert_eq!(read_channels(&Properties::default()), None);
        assert_eq!(light(LightKind::Point, &[]).unwrap().channels, DEFAULT_CHANNELS);
    }

    #[test]
    fn a_light_shines_along_the_forward_axis() {
        let q = crate::skeletal_mesh::rotator_to_quat(-90.0, 0.0, 0.0);
        let [x, y, z] = convert_vector(q[0], q[1], q[2]);
        let place = Transform { rotation: [x, y, z, q[3]], ..Transform::IDENTITY };
        let found = read_light(LightKind::Directional, &[], &place).unwrap();
        assert!(close(&found.direction, &[0.0, -1.0, 0.0], 1e-5), "{:?}", found.direction);
    }

    #[test]
    fn daylight_is_neutral_and_candles_are_warm() {
        let day = kelvin_to_rgb(6500.0);
        assert!(close(&day, &[1.0; 3], 0.08), "{day:?}");
        let candle = kelvin_to_rgb(2000.0);
        assert!(candle[0] > candle[1] && candle[1] > candle[2]);
    }

    #[test]
    fn the_sky_lights_from_above() {
        let plain = gather_sky(None, |_, _, _| [0.5; 3]);
        assert!([plain.up, plain.side, plain.down].iter().all(|c| close(c, &[0.5; 3], 1e-3)));
        let covered = gather_sky(Some([0.0; 3]), |_, _, _| [1.0; 3]);
        assert!(close(&covered.up, &[1.0; 3], 1e-3) && close(&covered.side, &[0.5; 3], 0.02) && covered.down == [0.0; 3]);
        let zenith = gather_sky(None, |face, _, _| [f32::from(u8::from(face == 4)); 3]);
        assert!(zenith.up[0] > zenith.side[0] && zenith.down[0] == 0.0);
    }
}
