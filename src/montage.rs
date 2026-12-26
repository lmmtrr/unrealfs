use crate::animation::{AnimInfo, SampledAnimation};
use crate::known_types::read_montage_properties;
use crate::package::{ObjectExport, Package};
use crate::properties::{read_object_header, PropValue, Properties};
use crate::reader::{Reader, Result};
use crate::skeletal_mesh::Bone;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

pub const MONTAGE_CLASSES: &[&str] = &["AnimMontage", "AnimComposite"];
pub(crate) const MIN_FPS: f32 = 30.0;
pub(crate) const MAX_FPS: f32 = 60.0;
const MAX_FRAMES: f32 = 100_000.0;
const EDGE: f32 = 1e-4;
const MIN_PIECE: f32 = 1e-3;
pub(crate) const VALUES: usize = 10;

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub animation: String,
    pub at: f32,
    pub start: f32,
    pub end: f32,
    pub rate: f32,
    pub loops: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    pub name: String,
    pub segments: Vec<Segment>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub name: String,
    pub at: f32,
    pub next: Option<usize>,
}

pub struct Montage {
    pub name: String,
    pub skeleton: Option<String>,
    pub slots: Vec<Slot>,
    pub sections: Vec<Section>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Choice {
    pub name: &'static str,
    pub options: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Flow {
    pub pieces: Vec<(f32, f32)>,
    pub loop_at: Option<f32>,
}

pub struct Part {
    pub segment: Segment,
    pub source: SampledAnimation,
}

pub(crate) fn float(props: &Properties, name: &str, default: f32) -> f32 {
    match props.get(name) {
        Some(PropValue::Float(v)) if v.is_finite() => *v,
        _ => default,
    }
}

pub(crate) fn package_path(pkg: &Package, props: &Properties, name: &str) -> Option<String> {
    match props.get(name) {
        Some(PropValue::Object(i)) => pkg.import_path(*i).map(|p| p.split('.').next().unwrap_or(&p).to_string()),
        _ => None,
    }
}

fn name_of<'a>(props: &'a Properties, key: &str) -> Option<&'a str> {
    match props.get(key) {
        Some(PropValue::Name(n)) if !n.is_empty() && n != "None" => Some(n),
        _ => None,
    }
}

fn section_time(props: &Properties) -> f32 {
    let link = float(props, "LinkValue", float(props, "StartTime", 0.0));
    let method = name_of(props, "LinkMethod").and_then(|m| m.rsplit("::").next());
    match method {
        Some("Relative") => float(props, "SegmentBeginTime", 0.0) + link,
        Some("Proportional") => float(props, "SegmentBeginTime", 0.0) + link * float(props, "SegmentLength", 0.0),
        _ => link,
    }
}

fn read_sections(props: &Properties) -> Vec<Section> {
    let Some(PropValue::Array(sections)) = props.get("CompositeSections") else { return Vec::new() };
    let mut found: Vec<(&str, f32, Option<&str>)> = sections
        .iter()
        .filter_map(|s| match s {
            PropValue::Struct(s) => Some((name_of(s, "SectionName")?, section_time(s).max(0.0), name_of(s, "NextSectionName"))),
            _ => None,
        })
        .collect();
    found.sort_by(|a, b| a.1.total_cmp(&b.1));
    let index = |name: &str| found.iter().position(|s| s.0.eq_ignore_ascii_case(name));
    found.iter().map(|&(name, at, next)| Section { name: name.to_string(), at, next: next.and_then(index) }).collect()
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
    let props = match read_object_header(pkg, export, &mut Reader::new(pkg.export_data(export).ok()?)) {
        Ok(props) => props,
        Err(_) if pkg.lacks_mappings() => read_montage_properties(pkg, export)?,
        Err(_) => return None,
    };
    let tracks: Vec<(&str, Vec<Segment>)> = match props.get("SlotAnimTracks") {
        Some(PropValue::Array(slots)) => slots
            .iter()
            .filter_map(|s| match s {
                PropValue::Struct(s) => Some((name_of(s, "SlotName").unwrap_or_default(), read_segments(pkg, s.get("AnimTrack")))),
                _ => None,
            })
            .collect(),
        _ => vec![("", read_segments(pkg, props.get("AnimationTrack")))],
    };
    let mut slots: Vec<Slot> = Vec::new();
    for (name, segments) in tracks.into_iter().filter(|t| !t.1.is_empty()) {
        match slots.iter_mut().find(|s| s.segments == segments) {
            Some(same) => same.name = format!("{} / {}", same.name, name),
            None => slots.push(Slot { name: name.to_string(), segments }),
        }
    }
    Some(Montage { name: export.object_name.clone(), skeleton: package_path(pkg, &props, "Skeleton"), slots, sections: read_sections(&props) })
}

pub fn has_choices(pkg: &Package) -> bool {
    read_montage(pkg).is_some_and(|m| !m.choices().is_empty())
}

impl Montage {
    pub fn choices(&self) -> Vec<Choice> {
        let mut choices = Vec::new();
        if self.sections.len() > 1 {
            let whole = std::iter::once(String::new());
            choices.push(Choice { name: "section", options: self.sections.iter().map(|s| s.name.clone()).chain(whole).collect() });
        }
        if self.slots.len() > 1 {
            choices.push(Choice { name: "slot", options: self.slots.iter().map(|s| s.name.clone()).collect() });
        }
        choices
    }

    fn chosen(&self, name: &str, at: &[f32]) -> usize {
        let choices = self.choices();
        let Some(i) = choices.iter().position(|c| c.name == name) else { return 0 };
        at.get(i).map(|v| *v as usize).filter(|v| *v < choices[i].options.len()).unwrap_or(0)
    }

    pub fn slot(&self, at: &[f32]) -> usize {
        self.chosen("slot", at)
    }

    pub fn flow(&self, at: &[f32], length: f32) -> Flow {
        let whole = Flow { pieces: vec![(0.0, length)], loop_at: None };
        let first = self.chosen("section", at);
        if first >= self.sections.len() {
            return whole;
        }
        let bound = |i: usize| match i {
            0 => 0.0,
            _ => self.sections.get(i).map_or(length, |s| s.at.min(length)),
        };
        let mut entered = vec![None; self.sections.len()];
        let mut flow = Flow { pieces: Vec::new(), loop_at: None };
        let mut time = 0.0;
        let mut next = Some(first);
        while let Some(i) = next {
            if let Some(start) = entered[i] {
                flow.loop_at = Some(start).filter(|s| *s > 0.0 && time - s > MIN_PIECE);
                break;
            }
            entered[i] = Some(time);
            let (from, to) = (bound(i), bound(i + 1));
            if to - from > MIN_PIECE {
                flow.pieces.push((from, to));
                time += to - from;
            }
            next = self.sections[i].next;
        }
        if flow.pieces.is_empty() { whole } else { flow }
    }
}

impl Flow {
    fn length(&self) -> f32 {
        self.pieces.iter().map(|p| p.1 - p.0).sum()
    }

    fn montage_time(&self, time: f32) -> (f32, f32) {
        let mut begin = 0.0;
        for (i, &(from, to)) in self.pieces.iter().enumerate() {
            let is_last = i + 1 == self.pieces.len();
            if is_last || time + EDGE < begin + to - from {
                return ((from + time - begin).clamp(from, to), to);
            }
            begin += to - from;
        }
        (0.0, 0.0)
    }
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

pub fn montage_length<'a>(segments: impl Iterator<Item = &'a Segment>) -> f32 {
    segments.map(|s| s.at + s.length()).fold(0.0, f32::max)
}

pub(crate) fn fps(info: &AnimInfo) -> f32 {
    if info.length > 0.0 && info.num_frames > 1 { (info.num_frames - 1) as f32 / info.length } else { MIN_FPS }
}

pub fn montage_info(name: &str, skeleton: Option<String>, parts: &[(&Segment, &AnimInfo)], flow: &Flow) -> Result<AnimInfo> {
    let additive = parts.first().and_then(|p| p.1.additive.clone());
    if parts.iter().any(|p| p.1.additive != additive) {
        return Err(format!("{} mixes additive and full animations", name));
    }
    let length = flow.length();
    let rate = parts.iter().map(|p| fps(p.1)).fold(MIN_FPS, f32::max).min(MAX_FPS);
    let frames = (length * rate).round() + 1.0;
    if !(2.0..=MAX_FRAMES).contains(&frames) {
        return Err(format!("{} has an implausible length {}", name, length));
    }
    Ok(AnimInfo { name: name.to_string(), skeleton, num_frames: frames as u32, length, additive })
}

pub(crate) fn index_of(names: &[String]) -> HashMap<String, usize> {
    names.iter().enumerate().map(|(i, n)| (n.clone(), i)).collect()
}

pub(crate) fn merge_names<'a>(lists: impl Iterator<Item = &'a Vec<String>>) -> Vec<String> {
    let mut seen = HashSet::new();
    lists.flatten().filter(|n| seen.insert(n.as_str())).cloned().collect()
}

pub(crate) fn rest_values(rest: &[Bone], bone: &str, is_additive: bool) -> [f32; VALUES] {
    match rest.iter().find(|b| b.name == bone) {
        _ if is_additive => [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0],
        Some(b) => [&b.translation[..], &b.rotation[..], &b.scale[..]].concat().try_into().unwrap(),
        None => [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
    }
}

pub(crate) fn mix(a: &[f32], b: &[f32], t: f32, out: &mut [f32]) {
    out.iter_mut().enumerate().for_each(|(i, v)| *v = a[i] + (b[i] - a[i]) * t);
    let length = out[3..7].iter().map(|v| v * v).sum::<f32>().sqrt();
    if length > 0.0 {
        out[3..7].iter_mut().for_each(|v| *v /= length);
    }
}

pub fn join_montage(name: &str, skeleton: Option<String>, parts: &[Part], flow: &Flow, rest: &[Bone]) -> Result<SampledAnimation> {
    let infos: Vec<_> = parts.iter().map(|p| (&p.segment, &p.source.info)).collect();
    let info = montage_info(name, skeleton, &infos, flow)?;
    let frames = info.num_frames as usize;
    let spots: Vec<(usize, usize, f32)> = (0..frames)
        .map(|f| {
            let (time, end) = flow.montage_time(info.length * f as f32 / (frames - 1) as f32);
            let part = parts.iter().rposition(|p| p.segment.at <= time + EDGE && p.segment.at < end - EDGE).unwrap_or(0);
            let source = &parts[part].source.info;
            let last = source.num_frames.saturating_sub(1) as f32;
            let at = (parts[part].segment.source_time(time) * fps(source)).clamp(0.0, last);
            (part, at as usize, at.fract())
        })
        .collect();
    let bones = merge_names(parts.iter().map(|p| &p.source.bones));
    let curves = merge_names(parts.iter().map(|p| &p.source.curves));
    let bone_at: Vec<_> = parts.iter().map(|p| index_of(&p.source.bones)).collect();
    let curve_at: Vec<_> = parts.iter().map(|p| index_of(&p.source.curves)).collect();
    let mut channels = Vec::with_capacity(bones.len());
    let mut samples = Vec::with_capacity(bones.len() * frames * VALUES);
    for bone in &bones {
        let tracks: Vec<Option<usize>> = bone_at.iter().map(|m| m.get(bone).copied()).collect();
        let has = |part: usize, c: usize| tracks[part].is_some_and(|t| parts[part].source.channels[t][c]);
        let base = rest_values(rest, bone, info.additive.is_some());
        channels.push(std::array::from_fn(|c| (0..parts.len()).any(|p| has(p, c))));
        let mut previous: Option<[f32; 4]> = None;
        for &(part, frame, t) in &spots {
            let mut out = base;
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
    let loop_frame = flow.loop_at.map(|t| (t / info.length * (frames - 1) as f32 - 1e-2).ceil() as u32).filter(|f| *f + 1 < info.num_frames);
    Ok(SampledAnimation { info, bones, channels, samples, curves, curve_samples, loop_frame })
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
        SampledAnimation { info, bones: vec![bone.into()], channels: vec![[true, true, false]], samples, curves: Vec::new(), curve_samples: Vec::new(), loop_frame: None }
    }

    fn whole(length: f32) -> Flow {
        Flow { pieces: vec![(0.0, length)], loop_at: None }
    }

    fn montage(sections: &[(&str, f32, Option<usize>)]) -> Montage {
        let sections = sections.iter().map(|&(name, at, next)| Section { name: name.into(), at, next }).collect();
        Montage { name: "m".into(), skeleton: None, slots: Vec::new(), sections }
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
        let joined = join_montage("m", None, &parts, &whole(2.0), &[]).unwrap();
        assert_eq!((joined.info.num_frames, joined.info.length), (61, 2.0));
        let x = |f: usize| joined.samples[f * VALUES];
        assert_eq!(joined.loop_frame, None);
        assert!((x(15) - 0.5).abs() < 1e-3 && (x(30) - 5.0).abs() < 1e-3 && (x(60) - 6.0).abs() < 1e-3);
        assert_eq!(joined.channels, [[true, true, false]]);
    }

    #[test]
    fn a_bone_missing_from_a_segment_rests() {
        let parts = [Part { segment: segment(0.0, 0.0, 1.0, 1.0, 1), source: source("a", 1.0, 1.0) }, Part { segment: segment(1.0, 0.0, 1.0, 1.0, 1), source: source("b", 2.0, 2.0) }];
        let rest = Bone { name: "a".into(), parent: -1, rotation: [0.0, 0.0, 0.0, 1.0], translation: [9.0, 0.0, 0.0], scale: [1.0; 3] };
        let joined = join_montage("m", None, &parts, &whole(2.0), &[rest]).unwrap();
        assert_eq!(joined.bones, ["a", "b"]);
        assert_eq!((joined.samples[0], joined.samples[45 * VALUES]), (1.0, 9.0));
    }

    #[test]
    fn additive_and_full_animations_do_not_mix() {
        let mut other = source("a", 0.0, 1.0);
        other.info.additive = Some("AAT_LocalSpaceBase".into());
        let parts = [Part { segment: segment(0.0, 0.0, 1.0, 1.0, 1), source: source("a", 0.0, 1.0) }, Part { segment: segment(1.0, 0.0, 1.0, 1.0, 1), source: other }];
        assert!(join_montage("m", None, &parts, &whole(2.0), &[]).is_err());
    }

    #[test]
    fn sections_play_the_way_they_are_linked() {
        let montage = montage(&[("Start", 0.0, Some(1)), ("Loop", 1.0, Some(1)), ("End", 2.0, None)]);
        assert_eq!(montage.choices(), [Choice { name: "section", options: vec!["Start".into(), "Loop".into(), "End".into(), "".into()] }]);
        assert_eq!(montage.flow(&[], 3.0), Flow { pieces: vec![(0.0, 1.0), (1.0, 2.0)], loop_at: Some(1.0) });
        assert_eq!(montage.flow(&[1.0], 3.0), Flow { pieces: vec![(1.0, 2.0)], loop_at: None });
        assert_eq!(montage.flow(&[2.0], 3.0), Flow { pieces: vec![(2.0, 3.0)], loop_at: None });
        assert_eq!(montage.flow(&[3.0], 3.0), whole(3.0));
    }

    #[test]
    fn sections_may_jump_back_or_be_empty() {
        let jumping = montage(&[("A", 0.0, Some(2)), ("B", 1.0, None), ("C", 2.0, Some(1))]);
        assert_eq!(jumping.flow(&[], 3.0), Flow { pieces: vec![(0.0, 1.0), (2.0, 3.0), (1.0, 2.0)], loop_at: None });
        let empty = montage(&[("A", 0.0, Some(0)), ("B", 0.0, Some(0)), ("C", 1.0, None)]);
        assert_eq!(empty.flow(&[], 3.0), whole(3.0));
        assert_eq!(empty.flow(&[1.0], 3.0), Flow { pieces: vec![(0.0, 1.0)], loop_at: None });
        assert_eq!(montage(&[("A", 0.0, Some(0))]).choices(), []);
    }

    #[test]
    fn a_looping_section_ends_on_its_own_pose() {
        let parts = [0.0, 10.0, 20.0].map(|v| Part { segment: segment(v / 10.0, 0.0, 1.0, 1.0, 1), source: source("a", v, v + 1.0) });
        let flow = Flow { pieces: vec![(0.0, 1.0), (1.0, 2.0)], loop_at: Some(1.0) };
        let joined = join_montage("m", None, &parts, &flow, &[]).unwrap();
        let x = |f: usize| joined.samples[f * VALUES];
        assert_eq!((joined.info.num_frames, joined.loop_frame), (61, Some(30)));
        assert!((x(29) - 29.0 / 30.0).abs() < 1e-3 && (x(30) - 10.0).abs() < 1e-3 && (x(60) - 11.0).abs() < 1e-3);
    }
}
