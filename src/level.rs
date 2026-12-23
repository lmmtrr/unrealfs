use crate::components::{export_at, read_props, Component, MeshInstance, Placement, Transform};
use crate::fog::{is_fog, read_fog, LevelFog};
use crate::landscape::{landscape_roots, read_landscapes};
use crate::light::{light_kind, read_light, LevelLight, LightKind, DEFAULT_CHANNELS};
use crate::package::{ObjectExport, Package};
use crate::properties::{prop_bool, prop_object, read_object_header, PropValue, Properties};
use crate::reader::Reader;
use crate::skeletal_mesh::{convert_vector, MeshData, UNIT_SCALE};
use std::collections::HashMap;

const MAX_DEPTH: usize = 64;
const MAX_ARCHETYPES: usize = 16;
const MAX_ELEMENT_SIZE: usize = 144;
const AFFINE_TOLERANCE: f64 = 1e-3;

#[derive(Debug, Clone, PartialEq)]
pub struct LevelPart {
    pub path: String,
    pub materials: Vec<Option<String>>,
    pub transforms: Vec<Transform>,
    pub channels: u8,
}

pub fn level_instances(parts: Vec<LevelPart>, is_static: impl Fn(&str) -> bool) -> Vec<MeshInstance> {
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for LevelPart { path, materials, transforms, channels } in parts {
        let mut key = || {
            let count = used.entry(path.clone()).or_insert(0);
            *count += 1;
            if *count == 1 { path.clone() } else { format!("{}#{}", path, count) }
        };
        if is_static(&path) {
            out.push(MeshInstance { key: key(), path: path.clone(), placement: None, copies: transforms, materials, channels });
            continue;
        }
        for transform in transforms {
            let placement = Some(Placement { host: None, bone: None, transform });
            out.push(MeshInstance { key: key(), path: path.clone(), placement, copies: Vec::new(), materials: materials.clone(), channels });
        }
    }
    out
}

struct Node {
    component: Component,
    parent: i32,
    instances: Option<Vec<Transform>>,
}

pub struct Level {
    nodes: HashMap<i32, Node>,
    order: Vec<i32>,
}

pub fn is_level(pkg: &Package) -> bool {
    pkg.exports.iter().any(|e| pkg.export_class_name(e) == Some("World"))
}

pub fn is_mesh_component(class: &str) -> bool {
    class.ends_with("StaticMeshComponent") || class.ends_with("SkeletalMeshComponent")
}

fn archetype<'a>(pkg: &'a Package, export: &ObjectExport, find: &impl Fn(&str) -> Option<&'a Package>) -> Option<(&'a Package, &'a ObjectExport)> {
    if export.template_index > 0 {
        return Some((pkg, export_at(pkg, export.template_index)?));
    }
    let path = pkg.import_path(export.template_index).filter(|p| !p.starts_with("/Script/"))?;
    let names: Vec<&str> = path.split('.').collect();
    let [package, .., owner, name] = names.as_slice() else { return None };
    let source = find(package)?;
    let found = source.exports.iter().find(|e| e.object_name == *name && source.object_name(e.outer_index) == Some(owner))?;
    Some((source, found))
}

fn lineage<'a>(pkg: &'a Package, export: &'a ObjectExport, find: &impl Fn(&str) -> Option<&'a Package>) -> Vec<(&'a Package, &'a ObjectExport)> {
    let mut chain = vec![(pkg, export)];
    while let Some(next) = chain.last().filter(|_| chain.len() < MAX_ARCHETYPES).and_then(|(p, e)| archetype(p, e, find)) {
        chain.push(next);
    }
    chain
}

fn read_component<'a>(pkg: &'a Package, export: &'a ObjectExport, find: &impl Fn(&str) -> Option<&'a Package>) -> Option<Component> {
    let mut out = Component::default();
    for (pkg, export) in lineage(pkg, export, find).into_iter().rev() {
        out.overlay(Component::read(pkg, &export.object_name, &read_props(pkg, export)?));
    }
    Some(out)
}

fn actor_hidden(pkg: &Package, component: &ObjectExport) -> bool {
    export_at(pkg, component.outer_index).and_then(|e| read_props(pkg, e)).is_some_and(|p| prop_bool(&p, "bHidden"))
}

fn matrix_at(data: &[u8], wide: bool) -> [[f64; 4]; 4] {
    std::array::from_fn(|row| {
        std::array::from_fn(|column| {
            let at = row * 4 + column;
            if wide {
                f64::from_le_bytes(data[at * 8..at * 8 + 8].try_into().unwrap())
            } else {
                f32::from_le_bytes(data[at * 4..at * 4 + 4].try_into().unwrap()) as f64
            }
        })
    })
}

fn is_affine(m: &[[f64; 4]; 4]) -> bool {
    let finite = m.iter().flatten().all(|v| v.is_finite());
    finite && m[..3].iter().all(|row| row[3].abs() < AFFINE_TOLERANCE) && (m[3][3] - 1.0).abs() < AFFINE_TOLERANCE
}

fn decompose(m: &[[f64; 4]; 4]) -> Transform {
    let cross = [
        m[1][1] * m[2][2] - m[1][2] * m[2][1],
        m[1][2] * m[2][0] - m[1][0] * m[2][2],
        m[1][0] * m[2][1] - m[1][1] * m[2][0],
    ];
    let mirrored = m[0][0] * cross[0] + m[0][1] * cross[1] + m[0][2] * cross[2] < 0.0;
    let mut scale: [f64; 3] = std::array::from_fn(|i| (m[i][0] * m[i][0] + m[i][1] * m[i][1] + m[i][2] * m[i][2]).sqrt());
    if mirrored {
        scale[0] = -scale[0];
    }
    let r: [[f64; 3]; 3] = std::array::from_fn(|i| std::array::from_fn(|j| if scale[i].abs() > 1e-12 { m[i][j] / scale[i] } else { f64::from(u8::from(i == j)) }));
    let trace = r[0][0] + r[1][1] + r[2][2];
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [(r[1][2] - r[2][1]) / s, (r[2][0] - r[0][2]) / s, (r[0][1] - r[1][0]) / s, s / 4.0]
    } else {
        let i = (0..3).max_by(|&a, &b| r[a][a].total_cmp(&r[b][b])).unwrap();
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        let s = (r[i][i] - r[j][j] - r[k][k] + 1.0).max(1e-12).sqrt() * 2.0;
        let mut q = [0.0; 4];
        q[i] = s / 4.0;
        q[j] = (r[i][j] + r[j][i]) / s;
        q[k] = (r[i][k] + r[k][i]) / s;
        q[3] = (r[j][k] - r[k][j]) / s;
        q
    };
    let vector = |v: [f64; 3]| convert_vector(v[0] as f32, v[1] as f32, v[2] as f32);
    let [x, y, z] = vector([q[0], q[1], q[2]]);
    Transform {
        translation: vector([m[3][0], m[3][1], m[3][2]]).map(|v| v * UNIT_SCALE),
        rotation: [x, y, z, q[3] as f32],
        scale: vector(scale),
    }
}

fn instances_at(data: &[u8]) -> Option<Vec<Transform>> {
    let int = |at: usize| Some(i32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let (size, count) = (usize::try_from(int(0)?).ok()?, usize::try_from(int(4)?).ok()?);
    if !(64..=MAX_ELEMENT_SIZE).contains(&size) || count == 0 {
        return None;
    }
    let items = data.get(8..8 + size.checked_mul(count)?)?;
    let read = |wide: bool| -> Option<Vec<Transform>> {
        items.chunks_exact(size).map(|item| Some(matrix_at(item, wide)).filter(is_affine).map(|m| decompose(&m))).collect()
    };
    if size >= 128 { read(true) } else { read(false) }
}

fn read_instances(pkg: &Package, export: &ObjectExport) -> Vec<Transform> {
    let Ok(data) = pkg.export_data(export) else { return Vec::new() };
    let mut r = Reader::new(data);
    if read_object_header(pkg, export, &mut r).is_err() {
        return Vec::new();
    }
    (r.pos..data.len()).find_map(|at| instances_at(&data[at..])).unwrap_or_default()
}

fn socket_transform(host: &MeshData, socket: &str) -> Option<Transform> {
    let found = host.sockets.iter().find(|s| s.name.eq_ignore_ascii_case(socket));
    let offset = found.map_or(Transform::IDENTITY, |s| Transform { translation: s.translation, rotation: s.rotation, scale: s.scale });
    let bone = found.map_or(socket, |s| s.bone.as_str());
    let mut index = host.bones.iter().position(|b| b.name.eq_ignore_ascii_case(bone));
    if index.is_none() {
        return found.map(|_| offset);
    }
    let mut out = offset;
    for _ in 0..host.bones.len() {
        let Some(bone) = index.and_then(|i| host.bones.get(i)) else { break };
        out = Transform { translation: bone.translation, rotation: bone.rotation, scale: bone.scale }.then(&out);
        index = usize::try_from(bone.parent).ok();
    }
    Some(out)
}

impl Level {
    pub fn read<'a>(pkg: &'a Package, find: impl Fn(&str) -> Option<&'a Package>) -> Level {
        let mut level = Level { nodes: HashMap::new(), order: Vec::new() };
        for (i, export) in pkg.exports.iter().enumerate() {
            let Some(class) = pkg.export_class_name(export).filter(|c| is_mesh_component(c)) else { continue };
            let index = i as i32 + 1;
            level.add(pkg, index, &find);
            let Some(node) = level.nodes.get_mut(&index) else { continue };
            if class.contains("Instanced") {
                node.instances = Some(read_instances(pkg, export));
            }
            if actor_hidden(pkg, export) {
                node.component.hidden = Some(true);
            }
            level.order.push(index);
        }
        level
    }

    fn add<'a>(&mut self, pkg: &'a Package, index: i32, find: &impl Fn(&str) -> Option<&'a Package>) {
        let mut next = index;
        while next > 0 && !self.nodes.contains_key(&next) {
            let Some(export) = export_at(pkg, next) else { return };
            let Some(component) = read_component(pkg, export, find) else { return };
            let parent = read_props(pkg, export).map_or(0, |p| prop_object(&p, "AttachParent"));
            self.nodes.insert(next, Node { component, parent, instances: None });
            next = parent;
        }
    }

    fn mesh_of(node: &Node) -> Option<&str> {
        node.component.mesh.as_ref()?.as_deref()
    }

    pub fn meshes(&self) -> impl Iterator<Item = &str> {
        self.order.iter().filter_map(|i| self.nodes.get(i)).filter(|n| n.component.hidden != Some(true)).filter_map(Self::mesh_of)
    }

    fn world<'a>(&self, index: i32, load: &impl Fn(&str) -> Option<(String, &'a MeshData)>) -> Transform {
        let mut out = Transform::IDENTITY;
        let mut next = index;
        for _ in 0..MAX_DEPTH {
            let Some(node) = self.nodes.get(&next) else { break };
            out = node.component.transform().then(&out);
            let host = node.component.socket.as_deref().zip(self.nodes.get(&node.parent).and_then(Self::mesh_of).and_then(load));
            if let Some(offset) = host.and_then(|(socket, (_, mesh))| socket_transform(mesh, socket)) {
                out = offset.then(&out);
            }
            next = node.parent;
        }
        out
    }

    pub fn landscapes<'a>(&mut self, pkg: &'a Package, find: impl Fn(&str) -> Option<&'a Package>) -> Vec<MeshData> {
        for root in landscape_roots(pkg) {
            self.add(pkg, root, &find);
        }
        read_landscapes(pkg, |root| self.world(root, &|_| None))
    }

    fn shown<'a>(&mut self, pkg: &'a Package, index: i32, find: &impl Fn(&str) -> Option<&'a Package>) -> Option<(Transform, Vec<Properties>)> {
        self.add(pkg, index, find);
        let export = export_at(pkg, index)?;
        if self.nodes.get(&index)?.component.hidden == Some(true) || actor_hidden(pkg, export) {
            return None;
        }
        let props = lineage(pkg, export, find).iter().map(|(pkg, export)| read_props(pkg, export).unwrap_or_default()).collect();
        Some((self.world(index, &|_| None), props))
    }

    pub fn fog<'a>(&mut self, pkg: &'a Package, find: impl Fn(&str) -> Option<&'a Package>) -> Option<LevelFog> {
        let found: Vec<i32> = (1..).zip(&pkg.exports).filter(|(_, e)| pkg.export_class_name(e).is_some_and(is_fog)).map(|(i, _)| i).collect();
        found.into_iter().find_map(|index| self.shown(pkg, index, &find).and_then(|(place, props)| read_fog(&props, &place)))
    }

    pub fn lights<'a>(&mut self, pkg: &'a Package, find: impl Fn(&str) -> Option<&'a Package>) -> Vec<LevelLight> {
        let mut out = Vec::new();
        for (i, export) in pkg.exports.iter().enumerate() {
            let Some(kind) = pkg.export_class_name(export).and_then(light_kind) else { continue };
            let index = i as i32 + 1;
            let Some((place, props)) = self.shown(pkg, index, &find) else { continue };
            let Some(mut light) = read_light(kind, &props, &place) else { continue };
            if kind == LightKind::Sky {
                light.cubemap = lineage(pkg, export, &find).iter().zip(&props).find_map(|((pkg, _), props)| match props.get("Cubemap") {
                    Some(PropValue::Object(i)) => pkg.import_path(*i),
                    _ => None,
                });
            }
            out.push(light);
        }
        out
    }

    pub fn place<'a>(&self, load: impl Fn(&str) -> Option<(String, &'a MeshData)>) -> Vec<LevelPart> {
        let mut parts: Vec<LevelPart> = Vec::new();
        let mut known: HashMap<(String, Vec<Option<String>>, u8), usize> = HashMap::new();
        for &index in &self.order {
            let node = &self.nodes[&index];
            if node.component.hidden == Some(true) {
                continue;
            }
            let Some((path, _)) = Self::mesh_of(node).and_then(&load) else { continue };
            let materials = node.component.materials.clone().filter(|m| m.iter().any(Option::is_some)).unwrap_or_default();
            let channels = node.component.channels.unwrap_or(DEFAULT_CHANNELS);
            let world = self.world(index, &load);
            let part = *known.entry((path.clone(), materials.clone(), channels)).or_insert_with(|| {
                parts.push(LevelPart { path, materials, transforms: Vec::new(), channels });
                parts.len() - 1
            });
            match &node.instances {
                Some(instances) => parts[part].transforms.extend(instances.iter().map(|t| world.then(t))),
                None => parts[part].transforms.push(world),
            }
        }
        parts.retain(|p| !p.transforms.is_empty());
        parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bulk(rows: &[[f32; 16]]) -> Vec<u8> {
        let mut out = vec![0, 0, 0, 0, 7];
        out.extend(64i32.to_le_bytes());
        out.extend((rows.len() as i32).to_le_bytes());
        out.extend(rows.iter().flatten().flat_map(|v| v.to_le_bytes()));
        out
    }

    fn close(a: &[f32], b: &[f32]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4)
    }

    #[test]
    fn instance_matrices_become_transforms() {
        let turned = [0.0, 2.0, 0.0, 0.0, -3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 4.0, 0.0, 100.0, 200.0, 300.0, 1.0];
        let data = bulk(&[turned]);
        let found = (0..data.len()).find_map(|at| instances_at(&data[at..])).unwrap();
        assert_eq!(found.len(), 1);
        let expected = crate::skeletal_mesh::rotator_to_quat(0.0, 90.0, 0.0);
        assert!(close(&found[0].translation, &[2.0, 3.0, 1.0]));
        assert!(close(&found[0].scale, &[3.0, 4.0, 2.0]));
        assert!(close(&found[0].rotation, &[expected[1], expected[2], expected[0], expected[3]]), "{:?}", found[0]);
    }

    #[test]
    fn mirrored_and_half_turned_instances_keep_their_points() {
        let rows = [
            [-1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        ];
        for row in rows {
            let placed = &instances_at(&bulk(&[row])[5..]).unwrap()[0];
            let at = Transform { translation: convert_vector(1.0, 2.0, 3.0), ..Transform::IDENTITY };
            let expected = convert_vector(row[0], 2.0 * row[5], 3.0 * row[10]);
            assert!(close(&placed.then(&at).translation, &expected), "{:?}", placed);
        }
    }

    #[test]
    fn other_data_is_not_taken_for_instances() {
        let mut row = [0.0; 16];
        row[3] = 5.0;
        assert!(instances_at(&bulk(&[row])[5..]).is_none());
        assert!(instances_at(&[64, 0, 0, 0, 0, 0, 0, 0]).is_none());
    }

    #[test]
    fn static_copies_share_one_entry_and_skinned_ones_do_not() {
        let part = |path: &str, material: Option<&str>| LevelPart {
            path: path.into(),
            materials: material.map(|m| Some(m.to_string())).into_iter().collect(),
            transforms: vec![Transform::IDENTITY; 2],
            channels: DEFAULT_CHANNELS,
        };
        let out = level_instances(vec![part("rock", None), part("rock", Some("moss")), part("deer", None)], |p| p == "rock");
        let shape: Vec<_> = out.iter().map(|i| (i.key.as_str(), i.copies.len(), i.placement.is_some())).collect();
        assert_eq!(shape, [("rock", 2, false), ("rock#2", 2, false), ("deer", 0, true), ("deer#2", 0, true)]);
    }

    #[test]
    fn sockets_follow_the_rest_pose_of_their_bone() {
        use crate::skeletal_mesh::{Bone, Socket};
        let bone = |name: &str, parent| Bone { name: name.into(), parent, rotation: [0.0, 0.0, 0.0, 1.0], translation: [0.0, 1.0, 0.0], scale: [1.0; 3] };
        let socket = Socket { name: "Grip".into(), bone: "hand".into(), rotation: [0.0, 0.0, 0.0, 1.0], translation: [0.5, 0.0, 0.0], scale: [1.0; 3] };
        let mesh = MeshData { bones: vec![bone("root", -1), bone("hand", 0)], sockets: vec![socket], ..MeshData::default() };
        assert_eq!(socket_transform(&mesh, "grip").unwrap().translation, [0.5, 2.0, 0.0]);
        assert_eq!(socket_transform(&mesh, "root").unwrap().translation, [0.0, 1.0, 0.0]);
        assert!(socket_transform(&mesh, "none").is_none());
    }
}
