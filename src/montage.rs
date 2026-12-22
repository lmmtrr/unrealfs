use crate::animation::{AnimInfo, SampledAnimation};
use crate::package::{ObjectExport, Package};
use crate::properties::{read_object_header, PropValue, Properties};
use crate::reader::{Reader, Result};
use crate::skeletal_mesh::Bone;
use std::collections::HashMap;

pub const MONTAGE_CLASSES: &[&str] = &["AnimMontage", "AnimComposite"];
const MIN_FPS: f32 = 30.0;
const MAX_FPS: f32 = 60.0;
const MAX_FRAMES: f32 = 100_000.0;
const VALUES: usize = 10;

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub animation: String,
    pub at: f32,
    pub start: f32,
    pub end: f32,
    pub rate: f32,
    pub loops: u32,
}

pub struct Montage {
    pub name: String,
    pub skeleton: Option<String>,
    pub segments: Vec<Segment>,
}

pub struct Part {
    pub segment: Segment,
    pub source: SampledAnimation,
}

fn float(props: &Properties, name: &str, default: f32) -> f32 {
    match props.get(name) {
        Some(PropValue::Float(v)) if v.is_finite() => *v,
        _ => default,
    }
}

fn package_path(pkg: &Package, props: &Properties, name: &str) -> Option<String> {
    match props.get(name) {
        Some(PropValue::Object(i)) => pkg.import_path(*i).map(|p| p.split('.').next().unwrap_or(&p).to_string()),
        _ => None,
    }
}

fn montage_export(pkg: &Package) -> Option<&ObjectExport> {
    pkg.exports.iter().find(|e| pkg.export_class_name(e).is_some_and(|c| MONTAGE_CLASSES.contains(&c)))
}

fn read_segments(pkg: &Package, track: Option<&PropValue>) -> Vec<Segment> {
    let Some(PropValue::Struct(track)) = track else { return Vec::new() };
    let Some(PropValue::Array(segments)) = track.get("AnimSegments") else { return Vec::new() };
    let mut out: Vec<Segment> = segments
        .iter()
        .filter_map(|s| {
            let PropValue::Struct(s) = s else { return None };
            let loops = match s.get("LoopingCount") {
                Some(PropValue::Int(n)) => (*n).clamp(1, 1000) as u32,
                _ => 1,
            };
            Some(Segment {
                animation: package_path(pkg, s, "AnimReference")?,
                at: float(s, "StartPos", 0.0),
                start: float(s, "AnimStartTime", 0.0),
                end: float(s, "AnimEndTime", 0.0),
                rate: float(s, "AnimPlayRate", 1.0),
                loops,
            })
        })
        .filter(|s| s.end > s.start && s.rate != 0.0)
        .collect();
    out.sort_by(|a, b| a.at.total_cmp(&b.at));
    out
}

pub fn read_montage(pkg: &Package) -> Option<Montage> {
    let export = montage_export(pkg)?;
    let props = read_object_header(pkg, export, &mut Reader::new(pkg.export_data(export).ok()?)).ok()?;
    let segments = match props.get("SlotAnimTracks") {
        Some(PropValue::Array(slots)) => slots
            .iter()
            .filter_map(|s| match s {
                PropValue::Struct(s) => Some(read_segments(pkg, s.get("AnimTrack"))),
                _ => None,
            })
            .find(|s| !s.is_empty())
            .unwrap_or_default(),
        _ => read_segments(pkg, props.get("AnimationTrack")),
    };
    Some(Montage { name: export.object_name.clone(), skeleton: package_path(pkg, &props, "Skeleton"), segments })
}

pub fn sequence_rate(pkg: &Package) -> f32 {
    let export = pkg.exports.iter().find(|e| pkg.export_class_name(e) == Some("AnimSequence"));
    let props = export.and_then(|e| read_object_header(pkg, e, &mut Reader::new(pkg.export_data(e).ok()?)).ok());
    props.map(|p| float(&p, "RateScale", 1.0)).filter(|r| *r != 0.0).unwrap_or(1.0)
}

impl Segment {
    pub fn length(&self) -> f32 {
        (self.end - self.start) * self.loops as f32 / self.rate.abs()
    }

    fn source_time(&self, time: f32) -> f32 {
        let span = self.end - self.start;
        let total = span * self.loops as f32;
        let run = ((time - self.at) * self.rate.abs()).clamp(0.0, total);
        let local = if run >= total { span } else { run % span };
        if self.rate < 0.0 { self.end - local } else { self.start + local }
    }
}

pub fn montage_length(segments: &[Segment]) -> f32 {
    segments.iter().map(|s| s.at + s.length()).fold(0.0, f32::max)
}

fn fps(info: &AnimInfo) -> f32 {
    if info.length > 0.0 && info.num_frames > 1 { (info.num_frames - 1) as f32 / info.length } else { MIN_FPS }
}

pub fn montage_info(name: &str, skeleton: Option<String>, parts: &[(&Segment, &AnimInfo)]) -> Result<AnimInfo> {
    let additive = parts.first().and_then(|p| p.1.additive.clone());
    if parts.iter().any(|p| p.1.additive != additive) {
        return Err(format!("{} mixes additive and full animations", name));
    }
    let length = parts.iter().map(|p| p.0.at + p.0.length()).fold(0.0, f32::max);
    let rate = parts.iter().map(|p| fps(p.1)).fold(MIN_FPS, f32::max).min(MAX_FPS);
    let frames = (length * rate).round() + 1.0;
    if !(2.0..=MAX_FRAMES).contains(&frames) {
        return Err(format!("{} has an implausible length {}", name, length));
    }
    Ok(AnimInfo { name: name.to_string(), skeleton, num_frames: frames as u32, length, additive })
}

fn mix(a: &[f32], b: &[f32], t: f32, out: &mut [f32]) {
    out.iter_mut().enumerate().for_each(|(i, v)| *v = a[i] + (b[i] - a[i]) * t);
    let length = out[3..7].iter().map(|v| v * v).sum::<f32>().sqrt();
    if length > 0.0 {
        out[3..7].iter_mut().for_each(|v| *v /= length);
    }
}

pub fn join_montage(name: &str, skeleton: Option<String>, parts: &[Part], rest: &[Bone]) -> Result<SampledAnimation> {
    let infos: Vec<_> = parts.iter().map(|p| (&p.segment, &p.source.info)).collect();
    let info = montage_info(name, skeleton, &infos)?;
    let frames = info.num_frames as usize;
    let spots: Vec<(usize, usize, f32)> = (0..frames)
        .map(|f| {
            let time = info.length * f as f32 / (frames - 1) as f32;
            let part = parts.iter().rposition(|p| p.segment.at <= time + 1e-4).unwrap_or(0);
            let source = &parts[part].source.info;
            let last = source.num_frames.saturating_sub(1) as f32;
            let at = (parts[part].segment.source_time(time) * fps(source)).clamp(0.0, last);
            (part, at as usize, at.fract())
        })
        .collect();
    let mut bones: Vec<String> = Vec::new();
    let mut curves: Vec<String> = Vec::new();
    let index = |names: &[String]| names.iter().enumerate().map(|(i, n)| (n.clone(), i)).collect::<HashMap<String, usize>>();
    let bone_at: Vec<_> = parts.iter().map(|p| index(&p.source.bones)).collect();
    let curve_at: Vec<_> = parts.iter().map(|p| index(&p.source.curves)).collect();
    for part in parts {
        bones.extend(part.source.bones.iter().filter(|b| !bones.contains(b)).cloned().collect::<Vec<_>>());
        curves.extend(part.source.curves.iter().filter(|c| !curves.contains(c)).cloned().collect::<Vec<_>>());
    }
    let mut channels = Vec::with_capacity(bones.len());
    let mut samples = Vec::with_capacity(bones.len() * frames * VALUES);
    for bone in &bones {
        let tracks: Vec<Option<usize>> = bone_at.iter().map(|m| m.get(bone).copied()).collect();
        let has = |part: usize, c: usize| tracks[part].is_some_and(|t| parts[part].source.channels[t][c]);
        let base = match rest.iter().find(|b| &b.name == bone).filter(|_| info.additive.is_none()) {
            Some(b) => [&b.translation[..], &b.rotation[..], &b.scale[..]].concat(),
            None if info.additive.is_some() => vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0],
            None => vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
        };
        channels.push(std::array::from_fn(|c| (0..parts.len()).any(|p| has(p, c))));
        let mut previous: Option<[f32; 4]> = None;
        for &(part, frame, t) in &spots {
            let mut out: [f32; VALUES] = base[..].try_into().unwrap();
            if let Some(track) = tracks[part] {
                let source = &parts[part].source;
                let count = source.info.num_frames as usize;
                let at = |f: usize| &source.samples[(track * count + f.min(count - 1)) * VALUES..][..VALUES];
                let mut mixed = [0.0; VALUES];
                mix(at(frame), at(frame + 1), t, &mut mixed);
                for (c, range) in [0..3, 3..7, 7..10].into_iter().enumerate() {
                    if has(part, c) {
                        out[range.clone()].copy_from_slice(&mixed[range]);
                    }
                }
            }
            if previous.is_some_and(|p| p.iter().zip(&out[3..7]).map(|(a, b)| a * b).sum::<f32>() < 0.0) {
                out[3..7].iter_mut().for_each(|v| *v = -*v);
            }
            previous = Some(out[3..7].try_into().unwrap());
            samples.extend(out);
        }
    }
    let mut curve_samples = Vec::with_capacity(curves.len() * frames);
    for curve in &curves {
        curve_samples.extend(spots.iter().map(|&(part, frame, t)| {
            let Some(&track) = curve_at[part].get(curve) else { return 0.0 };
            let source = &parts[part].source;
            let count = source.info.num_frames as usize;
            let at = |f: usize| source.curve_samples[track * count + f.min(count - 1)];
            at(frame) + (at(frame + 1) - at(frame)) * t
        }));
    }
    Ok(SampledAnimation { info, bones, channels, samples, curves, curve_samples })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(at: f32, start: f32, end: f32, rate: f32, loops: u32) -> Segment {
        Segment { animation: String::new(), at, start, end, rate, loops }
    }

    fn source(bone: &str, from: f32, to: f32) -> SampledAnimation {
        let frames = 31;
        let samples = (0..frames).flat_map(|f| [from + (to - from) * f as f32 / 30.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]).collect();
        let info = AnimInfo { name: "a".into(), skeleton: None, num_frames: frames, length: 1.0, additive: None };
        SampledAnimation { info, bones: vec![bone.into()], channels: vec![[true, true, false]], samples, curves: Vec::new(), curve_samples: Vec::new() }
    }

    #[test]
    fn segment_times_follow_rate_direction_and_loops() {
        assert_eq!(segment(1.0, 0.5, 1.0, 2.0, 1).source_time(1.125), 0.75);
        assert_eq!(segment(0.0, 0.0, 1.0, -1.0, 1).source_time(0.25), 0.75);
        assert_eq!(segment(0.0, 0.0, 1.0, 1.0, 3).source_time(2.25), 0.25);
        assert_eq!(segment(0.0, 0.0, 1.0, 1.0, 3).source_time(3.0), 1.0);
        assert_eq!(segment(0.0, 0.0, 1.0, -2.0, 3).length(), 1.5);
    }

    #[test]
    fn segments_play_one_after_another() {
        let parts = [Part { segment: segment(0.0, 0.0, 1.0, 1.0, 1), source: source("a", 0.0, 1.0) }, Part { segment: segment(1.0, 0.0, 1.0, 1.0, 1), source: source("a", 5.0, 6.0) }];
        let joined = join_montage("m", None, &parts, &[]).unwrap();
        assert_eq!((joined.info.num_frames, joined.info.length), (61, 2.0));
        let x = |f: usize| joined.samples[f * VALUES];
        assert!((x(15) - 0.5).abs() < 1e-3 && (x(30) - 5.0).abs() < 1e-3 && (x(60) - 6.0).abs() < 1e-3);
        assert_eq!(joined.channels, [[true, true, false]]);
    }

    #[test]
    fn a_bone_missing_from_a_segment_rests() {
        let parts = [Part { segment: segment(0.0, 0.0, 1.0, 1.0, 1), source: source("a", 1.0, 1.0) }, Part { segment: segment(1.0, 0.0, 1.0, 1.0, 1), source: source("b", 2.0, 2.0) }];
        let rest = Bone { name: "a".into(), parent: -1, rotation: [0.0, 0.0, 0.0, 1.0], translation: [9.0, 0.0, 0.0], scale: [1.0; 3] };
        let joined = join_montage("m", None, &parts, &[rest]).unwrap();
        assert_eq!(joined.bones, ["a", "b"]);
        assert_eq!((joined.samples[0], joined.samples[45 * VALUES]), (1.0, 9.0));
    }

    #[test]
    fn additive_and_full_animations_do_not_mix() {
        let mut other = source("a", 0.0, 1.0);
        other.info.additive = Some("AAT_LocalSpaceBase".into());
        let parts = [Part { segment: segment(0.0, 0.0, 1.0, 1.0, 1), source: source("a", 0.0, 1.0) }, Part { segment: segment(1.0, 0.0, 1.0, 1.0, 1), source: other }];
        assert!(join_montage("m", None, &parts, &[]).is_err());
    }
}
