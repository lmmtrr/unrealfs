use crate::components::{rotate, Transform};
use crate::skeletal_mesh::{Bone, MeshData};
use std::collections::{HashMap, HashSet};

fn local(bone: &Bone) -> Transform {
    Transform { translation: bone.translation, rotation: bone.rotation, scale: bone.scale }
}

fn globals(bones: &[Bone], locals: &[Transform]) -> Vec<Transform> {
    let mut out: Vec<Transform> = Vec::with_capacity(locals.len());
    for (bone, own) in bones.iter().zip(locals) {
        let parent = usize::try_from(bone.parent).ok().and_then(|p| out.get(p));
        out.push(parent.map_or(*own, |p| p.then(own)));
    }
    out
}

fn shared_locals(part: &MeshData, leader: &MeshData) -> Option<Vec<Transform>> {
    if part.bones.first()?.name != leader.bones.first()?.name {
        return None;
    }
    let parent_name = |bones: &[Bone], b: &Bone| usize::try_from(b.parent).ok().and_then(|p| bones.get(p)).map(|p| p.name.clone());
    let led: HashMap<&str, &Bone> = leader.bones.iter().map(|b| (b.name.as_str(), b)).collect();
    let found = |b: &Bone| led.get(b.name.as_str()).filter(|l| parent_name(&leader.bones, l) == parent_name(&part.bones, b)).map(|l| local(l));
    let shared: Vec<Option<Transform>> = part.bones.iter().map(found).collect();
    let hangs = |bone: u32| {
        let mut at = bone as usize;
        for _ in 0..part.bones.len() {
            match (part.bones.get(at).map(|b| usize::try_from(b.parent)), shared.get(at)) {
                (Some(Ok(_)), Some(Some(_))) => return true,
                (Some(Ok(parent)), _) => at = parent,
                _ => return false,
            }
        }
        false
    };
    let used: HashSet<u32> = part.skin_indices.iter().zip(&part.skin_weights).filter(|(_, w)| **w > 0.0).map(|(b, _)| *b).collect();
    if !used.into_iter().all(hangs) || shared.iter().zip(&part.bones).all(|(s, b)| s.is_none_or(|s| s.near(&local(b)))) {
        return None;
    }
    Some(shared.into_iter().zip(&part.bones).map(|(s, b)| s.unwrap_or_else(|| local(b))).collect())
}

struct Mover<'a> {
    from: Vec<Transform>,
    to: Vec<Transform>,
    turns: Vec<[f32; 4]>,
    bones: &'a [u32],
    weights: &'a [f32],
}

impl Mover<'_> {
    fn blend(&self, vertex: usize, at: [f32; 3], move_by: impl Fn(usize) -> Option<[f32; 3]>) -> [f32; 3] {
        let mut sum = [0.0; 3];
        let mut total = 0.0;
        for k in vertex * 4..vertex * 4 + 4 {
            let weight = self.weights[k];
            let Some(moved) = (weight > 0.0).then(|| move_by(self.bones[k] as usize)).flatten() else { continue };
            total += weight;
            for i in 0..3 {
                sum[i] += moved[i] * weight;
            }
        }
        if total > 0.0 { sum.map(|v| v / total) } else { at }
    }

    fn point(&self, vertex: usize, at: [f32; 3]) -> [f32; 3] {
        let placed = Transform { translation: at, ..Transform::IDENTITY };
        self.blend(vertex, at, |b| Some(self.to.get(b)?.point(placed.relative_to(self.from.get(b)?).translation)))
    }

    fn direction(&self, vertex: usize, v: [f32; 3]) -> [f32; 3] {
        self.blend(vertex, v, |b| Some(rotate(*self.turns.get(b)?, v)))
    }

    fn apply(&self, vertex: usize, values: &mut [f32], change: impl Fn(&Self, usize, [f32; 3]) -> [f32; 3]) {
        values.copy_from_slice(&change(self, vertex, [values[0], values[1], values[2]]));
    }
}

fn normalize(v: &mut [f32]) {
    let length = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if length > f32::EPSILON {
        v.iter_mut().for_each(|x| *x /= length);
    }
}

pub fn follow(part: &mut MeshData, leader: &MeshData) -> bool {
    let count = part.positions.len() / 3;
    if part.skin_indices.len() != count * 4 || part.skin_weights.len() != count * 4 {
        return false;
    }
    let Some(locals) = shared_locals(part, leader) else { return false };
    let from = globals(&part.bones, &part.bones.iter().map(local).collect::<Vec<_>>());
    let to = globals(&part.bones, &locals);
    let still = |t: &Transform| Transform { translation: [0.0; 3], scale: [1.0; 3], ..*t };
    let turns = from.iter().zip(&to).map(|(a, b)| still(b).then(&Transform::IDENTITY.relative_to(&still(a))).rotation).collect();
    let (bones, weights) = (std::mem::take(&mut part.skin_indices), std::mem::take(&mut part.skin_weights));
    let mover = Mover { from, to, turns, bones: &bones, weights: &weights };
    for (v, position) in part.positions.chunks_exact_mut(3).enumerate() {
        mover.apply(v, position, Mover::point);
    }
    for (v, normal) in part.normals.chunks_exact_mut(3).enumerate().take(count) {
        mover.apply(v, normal, Mover::direction);
        normalize(normal);
    }
    for morph in &mut part.morphs {
        for (i, &v) in morph.vertices.iter().enumerate().filter(|(_, v)| (**v as usize) < count) {
            for deltas in [&mut morph.position_deltas, &mut morph.normal_deltas] {
                mover.apply(v as usize, &mut deltas[i * 3..i * 3 + 3], Mover::direction);
            }
        }
    }
    (part.skin_indices, part.skin_weights) = (bones, weights);
    for (bone, own) in part.bones.iter_mut().zip(locals) {
        (bone.translation, bone.rotation, bone.scale) = (own.translation, own.rotation, own.scale);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUARTER: [f32; 4] = [0.0, 0.0, std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2];

    fn rig(heights: [f32; 2], turn: [f32; 4]) -> MeshData {
        let bone = |name: &str, parent, y, rotation| Bone { name: name.into(), parent, rotation, translation: [0.0, y, 0.0], scale: [1.0; 3] };
        let upright = [0.0, 0.0, 0.0, 1.0];
        MeshData { bones: vec![bone("root", -1, 0.0, upright), bone("spine", 0, heights[0], upright), bone("head", 1, heights[1], turn)], ..MeshData::default() }
    }

    fn head(heights: [f32; 2]) -> MeshData {
        let positions = vec![0.0, heights[0] + heights[1] + 0.1, 0.0];
        MeshData { positions, normals: vec![0.0, 1.0, 0.0], skin_indices: vec![2, 0, 0, 0], skin_weights: vec![1.0, 0.0, 0.0, 0.0], ..rig(heights, [0.0, 0.0, 0.0, 1.0]) }
    }

    fn close(a: &[f32], b: &[f32]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-5)
    }

    #[test]
    fn a_part_made_for_a_taller_body_moves_down_to_the_head_of_its_leader() {
        let mut part = head([1.2, 0.5]);
        assert!(follow(&mut part, &rig([1.0, 0.4], [0.0, 0.0, 0.0, 1.0])));
        assert!(close(&part.positions, &[0.0, 1.5, 0.0]), "{:?}", part.positions);
        assert!(close(&part.bones[2].translation, &[0.0, 0.4, 0.0]));
        assert!(!follow(&mut part, &rig([1.0, 0.4], [0.0, 0.0, 0.0, 1.0])));
    }

    #[test]
    fn normals_turn_with_the_bone() {
        let mut part = head([1.0, 0.5]);
        assert!(follow(&mut part, &rig([1.0, 0.5], QUARTER)));
        assert!(close(&part.positions, &[-0.1, 1.5, 0.0]), "{:?}", part.positions);
        assert!(close(&part.normals, &[-1.0, 0.0, 0.0]));
    }

    #[test]
    fn another_rig_is_left_alone() {
        let mut part = head([1.2, 0.5]);
        let mut other = rig([1.0, 0.4], [0.0, 0.0, 0.0, 1.0]);
        other.bones[0].name = "weapon".into();
        assert!(!follow(&mut part, &other));
        let mut barely = rig([1.0, 0.4], [0.0, 0.0, 0.0, 1.0]);
        barely.bones[1].name = "grip".into();
        assert!(!follow(&mut part, &barely));
        barely.bones[1].name = "spine".into();
        part.bones.push(Bone { name: "hair".into(), parent: 2, ..part.bones[2].clone() });
        part.skin_indices[0] = 3;
        assert!(follow(&mut part, &barely));
    }
}
