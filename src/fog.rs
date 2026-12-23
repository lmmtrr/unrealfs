use crate::components::Transform;
use crate::properties::{PropValue, Properties};
use crate::skeletal_mesh::UNIT_SCALE;
use serde::Serialize;

const FOG_CLASS: &str = "ExponentialHeightFogComponent";
const PER_UNIT: f32 = 1e-3;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FogLayer {
    pub density: f32,
    pub falloff: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LevelFog {
    pub layers: [FogLayer; 2],
    pub color: [f32; 3],
    pub opacity: f32,
    pub start: f32,
    pub cutoff: f32,
    pub glow: [f32; 3],
    pub glow_exponent: f32,
    pub glow_start: f32,
}

pub fn is_fog(class: &str) -> bool {
    class == FOG_CLASS
}

fn number(value: Option<&PropValue>, default: f32) -> f32 {
    match value {
        Some(PropValue::Float(v)) => *v,
        Some(PropValue::Int(v)) => *v as f32,
        _ => default,
    }
}

pub(crate) fn read_fog(chain: &[Properties], place: &Transform) -> Option<LevelFog> {
    let find = |name: &str| chain.iter().find_map(|props| props.get(name));
    let float = |name: &str, default: f32| number(find(name), default);
    let color = |names: [&str; 2], default: [f32; 3]| match names.into_iter().find_map(find) {
        Some(PropValue::Color([r, g, b, _])) => [*r, *g, *b],
        _ => default,
    };
    let second = |name: &str, default: f32| match find("SecondFogData") {
        Some(PropValue::Struct(fields)) => number(fields.get(name), default),
        _ => default,
    };
    let layer = |density: f32, falloff: f32, offset: f32| FogLayer {
        density: density.max(0.0) * PER_UNIT / UNIT_SCALE,
        falloff: falloff.max(0.0) * PER_UNIT / UNIT_SCALE,
        height: place.translation[1] + offset * UNIT_SCALE,
    };
    let layers = [
        layer(float("FogDensity", 0.02), float("FogHeightFalloff", 0.2), 0.0),
        layer(second("FogDensity", 0.0), second("FogHeightFalloff", 0.2), second("FogHeightOffset", 0.0)),
    ];
    let opacity = float("FogMaxOpacity", 1.0).clamp(0.0, 1.0);
    if opacity == 0.0 || layers.iter().all(|l| l.density == 0.0) {
        return None;
    }
    Some(LevelFog {
        layers,
        color: color(["FogInscatteringColor", "FogInscatteringLuminance"], [0.447, 0.638, 1.0]),
        opacity,
        start: float("StartDistance", 0.0).max(0.0) * UNIT_SCALE,
        cutoff: float("FogCutoffDistance", 0.0).max(0.0) * UNIT_SCALE,
        glow: color(["DirectionalInscatteringColor", "DirectionalInscatteringLuminance"], [0.25, 0.25, 0.125]),
        glow_exponent: float("DirectionalInscatteringExponent", 4.0),
        glow_start: float("DirectionalInscatteringStartDistance", 10000.0) * UNIT_SCALE,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(values: &[(&str, PropValue)]) -> Properties {
        values.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn fog_is_measured_in_metres() {
        let place = Transform { translation: [0.0, 3.0, 0.0], ..Transform::IDENTITY };
        let second = props(&[("FogDensity", PropValue::Float(0.1)), ("FogHeightOffset", PropValue::Float(-200.0))]);
        let own = props(&[("FogDensity", PropValue::Float(0.3)), ("StartDistance", PropValue::Float(6000.0)), ("SecondFogData", PropValue::Struct(second))]);
        let fog = read_fog(&[own], &place).unwrap();
        assert!((fog.layers[0].density - 0.03).abs() < 1e-6 && (fog.layers[0].falloff - 0.02).abs() < 1e-6);
        assert!((fog.layers[1].density - 0.01).abs() < 1e-6 && (fog.layers[1].height - 1.0).abs() < 1e-6);
        assert!((fog.start - 60.0).abs() < 1e-4 && fog.cutoff == 0.0);
    }

    #[test]
    fn invisible_fog_is_dropped() {
        assert!(read_fog(&[props(&[("FogDensity", PropValue::Float(0.0))])], &Transform::IDENTITY).is_none());
        assert!(read_fog(&[props(&[("FogMaxOpacity", PropValue::Float(0.0))])], &Transform::IDENTITY).is_none());
        assert!(read_fog(&[], &Transform::IDENTITY).is_some());
    }
}
