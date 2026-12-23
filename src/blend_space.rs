use crate::animation::{AnimInfo, SampledAnimation};
use crate::montage::{float, fps, index_of, merge_names, mix, package_path, rest_values, MAX_FPS, MIN_FPS, VALUES};
use crate::package::Package;
use crate::properties::{read_object_header, PropValue, Properties};
use crate::reader::{Reader, Result};
use crate::skeletal_mesh::Bone;
use serde::Serialize;

pub const BLEND_SPACE_CLASSES: &[&str] = &["BlendSpace", "BlendSpace1D", "AimOffsetBlendSpace", "AimOffsetBlendSpace1D"];
const CORNERS: usize = 3;
const SMALLEST_WEIGHT: f32 = 1e-5;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BlendAxis {
    pub name: String,
    pub min: f32,
    pub max: f32,
    #[serde(skip)]
    pub steps: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlendSample {
    pub animation: String,
    pub rate: f32,
    pub at: f32,
}

pub struct BlendSpace {
    pub name: String,
    pub skeleton: Option<String>,
    pub axes: Vec<BlendAxis>,
    pub samples: Vec<BlendSample>,
    pub grid: Vec<Vec<(usize, f32)>>,
}

pub struct BlendPart {
    pub weight: f32,
    pub rate: f32,
    pub source: SampledAnimation,
}

fn read_axis(props: &Properties, name: &str) -> BlendAxis {
    let empty = Properties::new();
    let axis = match props.get(name) {
        Some(PropValue::Struct(s)) => s,
        _ => &empty,
    };
    let label = match axis.get("DisplayName") {
        Some(PropValue::Name(n)) if !n.is_empty() && n != "None" => n.clone(),
        _ => String::new(),
    };
    let steps = match axis.get("GridNum") {
        Some(PropValue::Int(n)) => (*n).max(1) as usize,
        _ => 4,
    };
    BlendAxis { name: label, min: float(axis, "Min", 0.0), max: float(axis, "Max", 100.0), steps }
}

fn read_grid_point(value: &PropValue) -> Vec<(usize, f32)> {
    let PropValue::Struct(point) = value else { return Vec::new() };
    let key = |name: &str, i: usize| if i == 0 { name.to_string() } else { format!("{}[{}]", name, i) };
    (0..CORNERS)
        .filter_map(|i| match point.get(&key("Indices", i)) {
            Some(PropValue::Int(n)) => Some((usize::try_from(*n).ok()?, float(point, &key("Weights", i), 0.0))),
            _ => None,
        })
        .filter(|(_, w)| *w > 0.0)
        .collect()
}

pub fn read_blend_space(pkg: &Package) -> Option<BlendSpace> {
    let (export, class) = pkg.exports.iter().find_map(|e| pkg.export_class_name(e).filter(|c| BLEND_SPACE_CLASSES.contains(c)).map(|c| (e, c)))?;
    let props = read_object_header(pkg, export, &mut Reader::new(pkg.export_data(export).ok()?)).ok()?;
    let names: &[&str] = if class.ends_with("1D") { &["BlendParameters"] } else { &["BlendParameters", "BlendParameters[1]"] };
    let Some(PropValue::Array(samples)) = props.get("SampleData") else { return None };
    let samples = samples
        .iter()
        .map(|s| match s {
            PropValue::Struct(s) => BlendSample {
                animation: package_path(pkg, s, "Animation").unwrap_or_default(),
                rate: float(s, "RateScale", 1.0),
                at: if let Some(PropValue::Vector(v)) = s.get("SampleValue") { v[0] } else { 0.0 },
            },
            _ => BlendSample { animation: String::new(), rate: 1.0, at: 0.0 },
        })
        .collect();
    let grid = match props.get("GridSamples") {
        Some(PropValue::Array(points)) => points.iter().map(read_grid_point).collect(),
        _ => Vec::new(),
    };
    let space = BlendSpace {
        name: export.object_name.clone(),
        skeleton: package_path(pkg, &props, "Skeleton"),
        axes: names.iter().map(|n| read_axis(&props, n)).collect(),
        samples,
        grid,
    };
    space.is_usable().then_some(space)
}

impl BlendSpace {
    fn is_usable(&self) -> bool {
        let points = self.axes.iter().map(|a| a.steps + 1).product::<usize>();
        self.axes.iter().all(|a| a.max > a.min) && (self.grid.len() == points || (self.grid.is_empty() && self.axes.len() == 1))
    }

    fn between_samples(&self, at: f32) -> Vec<(usize, f32)> {
        let mut order: Vec<usize> = (0..self.samples.len()).collect();
        order.sort_by(|&a, &b| self.samples[a].at.total_cmp(&self.samples[b].at));
        let next = order.iter().position(|&i| self.samples[i].at >= at);
        match next {
            None => order.last().map(|&i| vec![(i, 1.0)]).unwrap_or_default(),
            Some(0) => vec![(order[0], 1.0)],
            Some(n) => {
                let (a, b) = (order[n - 1], order[n]);
                let t = (at - self.samples[a].at) / (self.samples[b].at - self.samples[a].at);
                vec![(a, 1.0 - t), (b, t)]
            }
        }
    }

    pub fn weights(&self, at: &[f32]) -> Vec<(usize, f32)> {
        let value = |i: usize| at.get(i).copied().filter(|v| v.is_finite()).unwrap_or(0.0).clamp(self.axes[i].min, self.axes[i].max);
        let raw = if self.grid.is_empty() {
            self.between_samples(value(0))
        } else {
            let mut points = vec![(0usize, 1.0f32)];
            for (i, axis) in self.axes.iter().enumerate() {
                let place = (value(i) - axis.min) / (axis.max - axis.min) * axis.steps as f32;
                let low = (place as usize).min(axis.steps - 1);
                let t = place - low as f32;
                points = points.iter().flat_map(|&(p, w)| [(p * (axis.steps + 1) + low, w * (1.0 - t)), (p * (axis.steps + 1) + low + 1, w * t)]).collect();
            }
            points.iter().flat_map(|&(p, w)| self.grid[p].iter().map(move |&(s, share)| (s, share * w))).collect()
        };
        let mut merged: Vec<(usize, f32)> = Vec::new();
        for (i, w) in raw {
            let Some(sample) = self.samples.get(i) else { continue };
            match merged.iter_mut().find(|m| self.samples[m.0].animation == sample.animation && self.samples[m.0].rate == sample.rate) {
                Some(m) => m.1 += w,
                None => merged.push((i, w)),
            }
        }
        merged.retain(|m| m.1 > SMALLEST_WEIGHT);
        merged
    }
}

pub fn blend_info(name: &str, skeleton: Option<String>, parts: &[(f32, f32, &AnimInfo)]) -> Result<AnimInfo> {
    let additive = parts.first().ok_or_else(|| format!("{} has no loaded animation", name))?.2.additive.clone();
    if parts.iter().any(|p| p.2.additive != additive) {
        return Err(format!("{} mixes additive and full animations", name));
    }
    let total: f32 = parts.iter().map(|p| p.0).sum();
    let length = parts.iter().map(|(w, rate, info)| w / total * info.length / if *rate == 0.0 { 1.0 } else { rate.abs() }).sum::<f32>();
    let rate = parts.iter().map(|p| fps(p.2)).fold(MIN_FPS, f32::max).min(MAX_FPS);
    let frames = (length * rate).round() + 1.0;
    if !(1.0..=100_000.0).contains(&frames) {
        return Err(format!("{} has an implausible length {}", name, length));
    }
    Ok(AnimInfo { name: name.to_string(), skeleton, num_frames: (frames as u32).max(2), length: length.max(1.0 / rate), additive })
}

pub fn blend(name: &str, skeleton: Option<String>, parts: &[BlendPart], rest: &[Bone]) -> Result<SampledAnimation> {
    let info = blend_info(name, skeleton, &parts.iter().map(|p| (p.weight, p.rate, &p.source.info)).collect::<Vec<_>>())?;
    let total: f32 = parts.iter().map(|p| p.weight).sum();
    let frames = info.num_frames as usize;
    let spot = |part: &BlendPart, frame: usize| {
        let phase = frame as f32 / (frames - 1) as f32;
        let at = if part.rate < 0.0 { 1.0 - phase } else { phase } * part.source.info.num_frames.saturating_sub(1) as f32;
        (at as usize, at.fract())
    };
    let bones = merge_names(parts.iter().map(|p| &p.source.bones));
    let curves = merge_names(parts.iter().map(|p| &p.source.curves));
    let bone_at: Vec<_> = parts.iter().map(|p| index_of(&p.source.bones)).collect();
    let curve_at: Vec<_> = parts.iter().map(|p| index_of(&p.source.curves)).collect();
    let mut channels = Vec::with_capacity(bones.len());
    let mut samples = Vec::with_capacity(bones.len() * frames * VALUES);
    for bone in &bones {
        let base = rest_values(rest, bone, info.additive.is_some());
        let tracks: Vec<Option<usize>> = bone_at.iter().map(|m| m.get(bone).copied()).collect();
        channels.push(std::array::from_fn(|c| parts.iter().zip(&tracks).any(|(p, t)| t.is_some_and(|t| p.source.channels[t][c]))));
        let mut previous: Option<[f32; 4]> = None;
        for f in 0..frames {
            let mut out = [0.0f32; VALUES];
            for (part, track) in parts.iter().zip(&tracks) {
                let mut own = base;
                if let Some(track) = *track {
                    let count = part.source.info.num_frames as usize;
                    let at = |f: usize| &part.source.samples[(track * count + f.min(count - 1)) * VALUES..][..VALUES];
                    let (frame, t) = spot(part, f);
                    let mut mixed = [0.0; VALUES];
                    mix(at(frame), at(frame + 1), t, &mut mixed);
                    for (c, range) in [0..3, 3..7, 7..10].into_iter().enumerate() {
                        if part.source.channels[track][c] {
                            own[range.clone()].copy_from_slice(&mixed[range]);
                        }
                    }
                }
                let share = part.weight / total;
                let flip = if out[3..7].iter().zip(&own[3..7]).map(|(a, b)| a * b).sum::<f32>() < 0.0 { -1.0 } else { 1.0 };
                out.iter_mut().zip(&own).enumerate().for_each(|(i, (o, v))| *o += v * share * if (3..7).contains(&i) { flip } else { 1.0 });
            }
            let length = out[3..7].iter().map(|v| v * v).sum::<f32>().sqrt();
            let sign = if previous.is_some_and(|p| p.iter().zip(&out[3..7]).map(|(a, b)| a * b).sum::<f32>() < 0.0) { -1.0 } else { 1.0 };
            if length > 0.0 {
                out[3..7].iter_mut().for_each(|v| *v *= sign / length);
            }
            previous = Some(out[3..7].try_into().unwrap());
            samples.extend(out);
        }
    }
    let mut curve_samples = Vec::with_capacity(curves.len() * frames);
    for curve in &curves {
        curve_samples.extend((0..frames).map(|f| {
            parts
                .iter()
                .zip(&curve_at)
                .filter_map(|(part, index)| {
                    let track = index.get(curve)?;
                    let count = part.source.info.num_frames as usize;
                    let at = |f: usize| part.source.curve_samples[track * count + f.min(count - 1)];
                    let (frame, t) = spot(part, f);
                    Some((at(frame) + (at(frame + 1) - at(frame)) * t) * part.weight / total)
                })
                .sum::<f32>()
        }));
    }
    Ok(SampledAnimation { info, bones, channels, samples, curves, curve_samples, loop_frame: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis(min: f32, max: f32, steps: usize) -> BlendAxis {
        BlendAxis { name: String::new(), min, max, steps }
    }

    fn sample(animation: &str, at: f32) -> BlendSample {
        BlendSample { animation: animation.into(), rate: 1.0, at }
    }

    fn part(weight: f32, x: f32, turn: [f32; 4], frames: u32, length: f32) -> BlendPart {
        let samples = (0..frames).flat_map(|f| [x + f as f32, 0.0, 0.0, turn[0], turn[1], turn[2], turn[3], 1.0, 1.0, 1.0]).collect();
        let info = AnimInfo { name: "a".into(), skeleton: None, num_frames: frames, length, additive: None };
        BlendPart { weight, rate: 1.0, source: SampledAnimation { info, bones: vec!["a".into()], channels: vec![[true, true, false]], samples, curves: vec!["c".into()], curve_samples: vec![x; frames as usize], loop_frame: None } }
    }

    #[test]
    fn grid_points_mix_their_samples() {
        let grid = vec![vec![(0, 1.0)], vec![(1, 1.0)], vec![(2, 1.0)], vec![(3, 1.0)]];
        let samples = ["a", "b", "c", "d"].map(|n| sample(n, 0.0)).to_vec();
        let space = BlendSpace { name: String::new(), skeleton: None, axes: vec![axis(-1.0, 1.0, 1), axis(0.0, 10.0, 1)], samples, grid };
        assert_eq!(space.weights(&[-1.0, 10.0]), [(1, 1.0)]);
        assert_eq!(space.weights(&[5.0, -3.0]), [(2, 1.0)]);
        assert_eq!(space.weights(&[0.0, 2.5]), [(0, 0.375), (1, 0.125), (2, 0.375), (3, 0.125)]);
    }

    #[test]
    fn samples_of_one_animation_count_once() {
        let grid = vec![vec![(0, 1.0)], vec![(1, 0.5), (0, 0.5)]];
        let space = BlendSpace { name: String::new(), skeleton: None, axes: vec![axis(0.0, 1.0, 1)], samples: vec![sample("a", 0.0), sample("a", 1.0)], grid };
        assert_eq!(space.weights(&[0.5]), [(0, 1.0)]);
    }

    #[test]
    fn a_line_without_a_grid_uses_the_neighbours() {
        let space = BlendSpace { name: String::new(), skeleton: None, axes: vec![axis(0.0, 100.0, 4)], samples: vec![sample("b", 80.0), sample("a", 40.0)], grid: Vec::new() };
        assert_eq!(space.weights(&[60.0]), [(1, 0.5), (0, 0.5)]);
        assert_eq!(space.weights(&[]), [(1, 1.0)]);
        assert_eq!(space.weights(&[100.0]), [(0, 1.0)]);
    }

    #[test]
    fn animations_of_different_length_share_one_phase() {
        let still = [0.0, 0.0, 0.0, 1.0];
        let joined = blend("m", None, &[part(1.0, 0.0, still, 31, 1.0), part(1.0, 100.0, still, 61, 2.0)], &[]).unwrap();
        assert_eq!((joined.info.length, joined.info.num_frames), (1.5, 46));
        assert_eq!((joined.samples[0], joined.samples[45 * VALUES]), (50.0, 95.0));
        assert_eq!((joined.curve_samples[0], joined.channels[0]), (50.0, [true, true, false]));
    }

    #[test]
    fn opposite_signs_of_one_rotation_do_not_cancel() {
        let joined = blend("m", None, &[part(0.5, 0.0, [0.6, 0.0, 0.0, 0.8], 2, 0.1), part(0.5, 0.0, [-0.6, 0.0, 0.0, -0.8], 2, 0.1)], &[]).unwrap();
        assert!((joined.samples[3].abs() - 0.6).abs() < 1e-5 && (joined.samples[6].abs() - 0.8).abs() < 1e-5);
    }

    #[test]
    fn a_single_frame_pose_still_plays() {
        let joined = blend("m", None, &[part(1.0, 3.0, [0.0, 0.0, 0.0, 1.0], 1, 0.0)], &[]).unwrap();
        assert_eq!((joined.info.num_frames, joined.samples[0], joined.samples[VALUES]), (2, 3.0, 3.0));
    }
}
