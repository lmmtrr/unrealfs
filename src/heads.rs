use crate::components::{MeshInstance, Placement, Transform};
use crate::light::DEFAULT_CHANNELS;
use crate::skeletal_mesh::MeshData;

const SAME_SIZE: f32 = 0.01;
const STANDS_TALLER: f32 = 1.2;
const EVEN: f32 = 0.05;
const UNEVEN: f32 = 0.2;

type Mesh<'a> = (&'a str, &'a MeshData);

fn stem(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase()
}

fn is_part(path: &str) -> bool {
    let name = stem(path);
    name.contains("face") || name.contains("head")
}

fn head_bone(mesh: &MeshData) -> Option<usize> {
    mesh.bones.iter().position(|b| {
        let name = b.name.to_ascii_lowercase();
        name.strip_suffix("head").is_some_and(|rest| rest.is_empty() || rest.ends_with(['-', '_', ' ']))
    })
}

fn bounds(mesh: &MeshData) -> [[f32; 3]; 2] {
    mesh.positions.chunks_exact(3).fold([[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]], |[low, high], p| {
        [std::array::from_fn(|i| low[i].min(p[i])), std::array::from_fn(|i| high[i].max(p[i]))]
    })
}

fn size(mesh: &MeshData) -> [f32; 3] {
    let [low, high] = bounds(mesh);
    std::array::from_fn(|i| high[i] - low[i])
}

fn coincide(a: &MeshData, b: &MeshData) -> bool {
    let margin = size(a).into_iter().fold(0.0, f32::max) * SAME_SIZE;
    bounds(a).iter().flatten().zip(bounds(b).iter().flatten()).all(|(x, y)| (x - y).abs() <= margin)
}

fn turn_of(mesh: &MeshData, bone: usize) -> Transform {
    let mut at = bone as i32;
    let mut turn = Transform::IDENTITY;
    for _ in 0..mesh.bones.len() {
        let Some(b) = usize::try_from(at).ok().and_then(|i| mesh.bones.get(i)) else { break };
        turn = Transform { rotation: b.rotation, ..Transform::IDENTITY }.then(&turn);
        at = b.parent;
    }
    turn
}

fn lean(mesh: &MeshData, axis: usize) -> f32 {
    let [low, high] = bounds(mesh);
    (low[axis] + high[axis]).abs() / (high[axis] - low[axis]).max(f32::EPSILON)
}

fn fits_bone_space(part: &MeshData, body: &MeshData, turn: &Transform) -> bool {
    let along = |local: usize, world: usize| turn.point(std::array::from_fn(|k| if k == local { 1.0 } else { 0.0 }))[world].abs();
    let size = size(part);
    let height: f32 = (0..3).map(|i| along(i, 1) * size[i]).sum();
    let side = if lean(body, 0) <= lean(body, 2) { 0 } else { 2 };
    let across = (0..3).max_by(|&a, &b| along(a, side).total_cmp(&along(b, side))).unwrap();
    height > size[1] * STANDS_TALLER || (lean(part, across) < EVEN && lean(part, side) > UNEVEN)
}

fn shared_prefix(a: &str, b: &str) -> usize {
    stem(a).bytes().zip(stem(b).bytes()).take_while(|(x, y)| x == y).count()
}

pub fn seat_heads(instances: &mut Vec<MeshInstance>, meshes: &[Mesh]) {
    let mut seats: Vec<(&str, Placement)> = Vec::new();
    let has_head = |key: &str| meshes.iter().any(|(path, mesh)| *path == key.split('#').next().unwrap_or(key) && head_bone(mesh).is_some());
    let is_seat = |p: &Placement| p.bone.is_some() && p.host.as_deref().is_some_and(has_head);
    let placed = |path: &str| instances.iter().find(|i| i.path == path).and_then(|i| i.placement.clone()).filter(is_seat);
    let parts: Vec<&Mesh> = meshes.iter().filter(|(path, mesh)| is_part(path) && head_bone(mesh).is_none()).collect();
    for (path, part) in parts.iter().filter(|(path, _)| placed(path).is_none()) {
        let twin = parts.iter().filter(|(_, other)| coincide(part, other)).find_map(|(other, _)| placed(other));
        let own = || {
            let hosts = meshes.iter().filter(|(host, _)| !is_part(host)).filter_map(|(host, mesh)| Some((host, mesh, head_bone(mesh)?)));
            let (host, mesh, bone) = hosts.max_by_key(|(host, mesh, _)| (shared_prefix(host, path), mesh.positions.len()))?;
            fits_bone_space(part, mesh, &turn_of(mesh, bone)).then(|| Placement {
                host: Some(host.to_string()),
                bone: Some(mesh.bones[bone].name.clone()),
                transform: Transform::IDENTITY,
            })
        };
        seats.extend(twin.or_else(own).map(|seat| (*path, seat)));
    }
    for (path, seat) in seats {
        match instances.iter_mut().find(|i| i.path == path) {
            Some(instance) => instance.placement = Some(seat),
            None => instances.push(MeshInstance {
                key: path.to_string(),
                path: path.to_string(),
                placement: Some(seat),
                copies: Vec::new(),
                materials: Vec::new(),
                channels: DEFAULT_CHANNELS,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skeletal_mesh::Bone;

    const ON_SIDE: [f32; 4] = [0.0, 0.0, std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2];

    fn body(rotation: [f32; 4]) -> MeshData {
        let bone = |name: &str, parent, rotation| Bone { name: name.into(), parent, rotation, translation: [0.0; 3], scale: [1.0; 3] };
        MeshData { positions: vec![-0.5, 0.0, -0.9, 0.5, 1.7, 0.1], bones: vec![bone("Root", -1, [0.0, 0.0, 0.0, 1.0]), bone("Spine-Head", 0, rotation)], ..MeshData::default() }
    }

    fn part(size: [f32; 3]) -> MeshData {
        MeshData { positions: [[0.0; 3], size].concat(), ..MeshData::default() }
    }

    fn seat(meshes: &[Mesh], mut instances: Vec<MeshInstance>) -> Vec<(String, Option<Placement>)> {
        seat_heads(&mut instances, meshes);
        instances.into_iter().map(|i| (i.path, i.placement)).collect()
    }

    #[test]
    fn a_part_modeled_in_bone_space_sits_on_the_head_bone_of_its_namesake() {
        let (own, other, face) = (body(ON_SIDE), body(ON_SIDE), part([0.2, 0.1, 0.15]));
        let seats = seat(&[("A/Other", &other), ("A/Own", &own), ("A/Own_Face", &face)], Vec::new());
        let placement = Placement { host: Some("A/Own".into()), bone: Some("Spine-Head".into()), transform: Transform::IDENTITY };
        assert_eq!(seats, [("A/Own_Face".to_string(), Some(placement))]);
    }

    #[test]
    fn an_upright_part_keeps_the_viewer_guess() {
        let face = MeshData { positions: vec![-0.1, 0.0, 0.0, 0.1, 0.2, 0.15], ..MeshData::default() };
        assert!(seat(&[("A/Own", &body(ON_SIDE)), ("A/Own_Face", &face)], Vec::new()).is_empty());
        assert!(seat(&[("A/Own", &body([0.0, 0.0, 0.0, 1.0])), ("A/Own_Face", &face)], Vec::new()).is_empty());
    }

    #[test]
    fn a_flat_part_is_turned_so_that_its_even_side_faces_sideways() {
        let half = 0.5;
        let own = body([-half, -half, half, half]);
        let mask = MeshData { positions: vec![-0.06, 0.0, -0.07, 0.02, 0.1, 0.07], ..MeshData::default() };
        let seats = seat(&[("A/Own", &own), ("A/Mask_Face", &mask)], Vec::new());
        assert_eq!(seats.len(), 1);
    }

    #[test]
    fn a_part_shares_the_seat_of_its_twin() {
        let face = part([0.2, 0.2, 0.15]);
        let transform = Transform { translation: [0.0, 0.3, 0.0], ..Transform::IDENTITY };
        let placement = Some(Placement { host: Some("A/Own".into()), bone: Some("Spine-Head".into()), transform });
        let instance = |path: &str, placement| MeshInstance { key: path.into(), path: path.into(), placement, copies: Vec::new(), materials: Vec::new(), channels: 0 };
        let instances = vec![instance("A/Face", None), instance("A/Face_Low", placement.clone())];
        let seats = seat(&[("A/Own", &body(ON_SIDE)), ("A/Face", &face), ("A/Face_Low", &face)], instances);
        assert_eq!(seats[0], ("A/Face".to_string(), placement));
    }

    #[test]
    fn a_part_tied_to_a_placeholder_moves_to_the_body() {
        let (own, face) = (body(ON_SIDE), part([0.2, 0.1, 0.15]));
        let mut placeholder = body(ON_SIDE);
        placeholder.bones.pop();
        let tied = Some(Placement { host: Some("A/Dummy".into()), bone: Some("Root".into()), transform: Transform::IDENTITY });
        let instances = vec![MeshInstance { key: "A/Own_Face".into(), path: "A/Own_Face".into(), placement: tied, copies: Vec::new(), materials: Vec::new(), channels: 0 }];
        let seats = seat(&[("A/Dummy", &placeholder), ("A/Own", &own), ("A/Own_Face", &face)], instances);
        assert_eq!(seats[0].1.as_ref().unwrap().host.as_deref(), Some("A/Own"));
    }
}
