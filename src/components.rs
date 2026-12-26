use crate::known_types::referenced_mesh;
use crate::light::{read_channels, DEFAULT_CHANNELS};
use crate::package::{ObjectExport, Package};
use crate::properties::{prop_bool, prop_name, prop_object, prop_vector, read_object_header, PropValue, Properties};
use crate::reader::Reader;
use crate::skeletal_mesh::{convert_vector, rotator_to_quat, MaterialSlot, MeshData, UNIT_SCALE};
use serde::Serialize;

const MAX_DEPTH: usize = 64;
const MAX_CLASS_DEPTH: usize = 16;
const EPSILON: f32 = 1e-4;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Transform {
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

impl Transform {
    pub const IDENTITY: Transform = Transform { translation: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3] };

    pub fn then(&self, child: &Transform) -> Transform {
        let scaled = std::array::from_fn(|i| self.scale[i] * child.translation[i]);
        let turned = rotate(self.rotation, scaled);
        Transform {
            translation: std::array::from_fn(|i| turned[i] + self.translation[i]),
            rotation: multiply(self.rotation, child.rotation),
            scale: std::array::from_fn(|i| self.scale[i] * child.scale[i]),
        }
    }

    pub fn point(&self, at: [f32; 3]) -> [f32; 3] {
        self.then(&Transform { translation: at, ..Transform::IDENTITY }).translation
    }

    pub fn relative_to(&self, base: &Transform) -> Transform {
        let [x, y, z, w] = base.rotation;
        let inverse = [-x, -y, -z, w];
        let divide = |v: f32, by: f32| if by.abs() > f32::EPSILON { v / by } else { 0.0 };
        let turned = rotate(inverse, std::array::from_fn(|i| self.translation[i] - base.translation[i]));
        Transform {
            translation: std::array::from_fn(|i| divide(turned[i], base.scale[i])),
            rotation: multiply(inverse, self.rotation),
            scale: std::array::from_fn(|i| divide(self.scale[i], base.scale[i])),
        }
    }

    pub fn near(&self, other: &Transform) -> bool {
        let close = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < EPSILON);
        let opposite = other.rotation.map(|v| -v);
        close(&self.translation, &other.translation)
            && close(&self.scale, &other.scale)
            && (close(&self.rotation, &other.rotation) || close(&self.rotation, &opposite))
    }
}

fn multiply(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

pub(crate) fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = q;
    let t = [2.0 * (y * v[2] - z * v[1]), 2.0 * (z * v[0] - x * v[2]), 2.0 * (x * v[1] - y * v[0])];
    [
        v[0] + w * t[0] + y * t[2] - z * t[1],
        v[1] + w * t[1] + z * t[0] - x * t[2],
        v[2] + w * t[2] + x * t[1] - y * t[0],
    ]
}

#[derive(Debug, Clone, Default)]
pub struct Component {
    name: String,
    parent: Option<String>,
    pub(crate) socket: Option<String>,
    location: Option<[f32; 3]>,
    rotation: Option<[f32; 3]>,
    scale: Option<[f32; 3]>,
    pub(crate) mesh: Option<Option<String>>,
    pub(crate) hidden: Option<bool>,
    pub(crate) materials: Option<Vec<Option<String>>>,
    pub(crate) channels: Option<u8>,
}

impl Component {
    pub(crate) fn transform(&self) -> Transform {
        let location = self.location.unwrap_or_default();
        let [pitch, yaw, roll] = self.rotation.unwrap_or_default();
        let scale = self.scale.unwrap_or([1.0; 3]);
        let q = rotator_to_quat(pitch, yaw, roll);
        let [x, y, z] = convert_vector(q[0], q[1], q[2]);
        Transform {
            translation: convert_vector(location[0], location[1], location[2]).map(|v| v * UNIT_SCALE),
            rotation: [x, y, z, q[3]],
            scale: convert_vector(scale[0], scale[1], scale[2]),
        }
    }

    pub(crate) fn read(pkg: &Package, name: &str, props: &Properties) -> Component {
        let flag = |key: &str| props.contains_key(key).then(|| prop_bool(props, key));
        let hidden = match (flag("bVisible"), flag("bHiddenInGame")) {
            (None, None) => None,
            (visible, hidden) => Some(visible == Some(false) || hidden == Some(true)),
        };
        let mesh = ["SkeletalMesh", "SkeletalMeshAsset", "SkinnedAsset", "StaticMesh"]
            .iter()
            .filter_map(|key| match props.get(*key) {
                Some(PropValue::Object(i)) => Some(pkg.import_path(*i)),
                _ => None,
            })
            .reduce(|a, b| a.or(b));
        let materials = match props.get("OverrideMaterials") {
            Some(PropValue::Array(items)) => Some(items.iter().map(|v| if let PropValue::Object(i) = v { pkg.import_path(*i) } else { None }).collect()),
            _ => None,
        };
        Component {
            name: name.to_string(),
            parent: pkg.object_name(prop_object(props, "AttachParent")).map(component_name),
            socket: socket_name(props, "AttachSocketName"),
            location: prop_vector(props, "RelativeLocation"),
            rotation: prop_vector(props, "RelativeRotation"),
            scale: prop_vector(props, "RelativeScale3D"),
            mesh,
            hidden,
            materials,
            channels: read_channels(props),
        }
    }

    pub(crate) fn overlay(&mut self, over: Component) {
        self.parent = over.parent.or(self.parent.take());
        self.socket = over.socket.or(self.socket.take());
        self.location = over.location.or(self.location);
        self.rotation = over.rotation.or(self.rotation);
        self.scale = over.scale.or(self.scale);
        self.mesh = over.mesh.or(self.mesh.take());
        self.hidden = over.hidden.or(self.hidden);
        self.materials = over.materials.or(self.materials.take());
        self.channels = over.channels.or(self.channels);
    }
}

fn component_name(object: &str) -> String {
    object.strip_suffix("_GEN_VARIABLE").unwrap_or(object).to_string()
}

fn socket_name(props: &Properties, key: &str) -> Option<String> {
    prop_name(props, key).filter(|n| !n.is_empty() && n != "None")
}

pub(crate) fn read_props(pkg: &Package, export: &ObjectExport) -> Option<Properties> {
    read_object_header(pkg, export, &mut Reader::new(pkg.export_data(export).ok()?)).ok()
}

fn read_component(pkg: &Package, name: &str, export: &ObjectExport) -> Option<Component> {
    match read_props(pkg, export) {
        Some(props) => Some(Component::read(pkg, name, &props)),
        None if pkg.lacks_mappings() => {
            Some(Component { name: name.to_string(), mesh: referenced_mesh(pkg, export).map(Some), ..Component::default() })
        }
        None => None,
    }
}

pub(crate) fn export_at(pkg: &Package, index: i32) -> Option<&ObjectExport> {
    pkg.exports.get(usize::try_from(index).ok()?.checked_sub(1)?)
}

fn class_export(pkg: &Package) -> Option<&ObjectExport> {
    pkg.exports.iter().find(|e| pkg.export_class_name(e).is_some_and(|c| c.ends_with("BlueprintGeneratedClass")))
}

fn put(out: &mut Vec<Component>, component: Component) {
    match out.iter_mut().find(|c| c.name.eq_ignore_ascii_case(&component.name)) {
        Some(existing) => existing.overlay(component),
        None => out.push(component),
    }
}

fn add_native(pkg: &Package, class: &ObjectExport, out: &mut Vec<Component>) {
    let default_name = format!("Default__{}", class.object_name);
    let Some(owner) = pkg.exports.iter().position(|e| e.object_name == default_name) else { return };
    for export in pkg.exports.iter().filter(|e| e.outer_index == owner as i32 + 1) {
        if let Some(component) = read_component(pkg, &export.object_name, export) {
            put(out, component);
        }
    }
}

fn add_script(pkg: &Package, out: &mut Vec<Component>) {
    let nodes: Vec<(i32, Properties)> = pkg
        .exports
        .iter()
        .enumerate()
        .filter(|(_, e)| pkg.export_class_name(e) == Some("SCS_Node"))
        .filter_map(|(i, e)| Some((i as i32 + 1, read_props(pkg, e)?)))
        .collect();
    let children = |props: &Properties| -> Vec<i32> {
        match props.get("ChildNodes") {
            Some(PropValue::Array(items)) => items.iter().filter_map(|v| if let PropValue::Object(i) = v { Some(*i) } else { None }).collect(),
            _ => Vec::new(),
        }
    };
    let name_of = |props: &Properties| prop_name(props, "InternalVariableName");
    for (index, props) in &nodes {
        let Some(name) = name_of(props) else { continue };
        let template = export_at(pkg, prop_object(props, "ComponentTemplate"));
        let mut component = template.and_then(|e| read_component(pkg, &name, e)).unwrap_or_else(|| Component { name: name.clone(), ..Component::default() });
        let owner = nodes.iter().find(|(_, p)| children(p).contains(index)).and_then(|(_, p)| name_of(p));
        component.parent = owner.or_else(|| socket_name(props, "ParentComponentOrVariableName")).or(component.parent);
        component.socket = socket_name(props, "AttachToName").or(component.socket);
        put(out, component);
    }
}

fn add_inherited(pkg: &Package, class: &ObjectExport, out: &mut Vec<Component>) {
    let Some(handler) = read_props(pkg, class)
        .and_then(|p| export_at(pkg, prop_object(&p, "InheritableComponentHandler")))
        .and_then(|e| read_props(pkg, e))
    else {
        return;
    };
    let Some(PropValue::Array(records)) = handler.get("Records") else { return };
    for record in records {
        let PropValue::Struct(record) = record else { continue };
        let Some(PropValue::Struct(key)) = record.get("ComponentKey") else { continue };
        let Some(name) = prop_name(key, "SCSVariableName") else { continue };
        if let Some(props) = export_at(pkg, prop_object(record, "ComponentTemplate")).and_then(|e| read_props(pkg, e)) {
            put(out, Component::read(pkg, &name, &props));
        }
    }
}

pub fn read_components<'a>(root: &'a Package, find: impl Fn(&str) -> Option<&'a Package>) -> Vec<Component> {
    let mut chain: Vec<(&Package, &ObjectExport)> = Vec::new();
    let mut next = class_export(root).map(|e| (root, e));
    while let Some((pkg, class)) = next.filter(|_| chain.len() < MAX_CLASS_DEPTH) {
        chain.push((pkg, class));
        next = pkg
            .import_path(class.super_index)
            .filter(|p| !p.starts_with("/Script/"))
            .and_then(|p| Some((find(&p)?, p)))
            .and_then(|(parent, p)| Some((parent, class_export(parent).filter(|e| p.ends_with(&format!(".{}", e.object_name)))?)));
    }
    let mut out = Vec::new();
    for (pkg, class) in chain.into_iter().rev() {
        add_native(pkg, class, &mut out);
        add_inherited(pkg, class, &mut out);
        add_script(pkg, &mut out);
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Placement {
    pub host: Option<String>,
    pub bone: Option<String>,
    #[serde(flatten)]
    pub transform: Transform,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeshInstance {
    pub key: String,
    pub path: String,
    pub placement: Option<Placement>,
    pub copies: Vec<Transform>,
    pub materials: Vec<Option<String>>,
    pub channels: u8,
}

impl MeshInstance {
    pub fn dress(&self, slots: &[MaterialSlot]) -> Vec<MaterialSlot> {
        let worn = |(i, slot): (usize, &MaterialSlot)| MaterialSlot { material: self.materials.get(i).cloned().flatten().or_else(|| slot.material.clone()), ..slot.clone() };
        slots.iter().enumerate().map(worn).collect()
    }
}

struct Resolved {
    attached: Option<(usize, String)>,
    transform: Transform,
}

struct Tree<'a> {
    components: &'a [Component],
    parents: Vec<Option<usize>>,
    root: Option<usize>,
    meshes: Vec<Option<(String, &'a MeshData, bool)>>,
}

impl<'a> Tree<'a> {
    fn new(components: &'a [Component], load: impl Fn(&str) -> Option<(String, &'a MeshData, bool)>) -> Self {
        let find = |name: &str| components.iter().position(|c| c.name.eq_ignore_ascii_case(name));
        let parents: Vec<Option<usize>> = components.iter().map(|c| c.parent.as_deref().and_then(find)).collect();
        let root = (0..components.len()).find(|&i| components[i].parent.is_none() && parents.contains(&Some(i)));
        let meshes = components.iter().map(|c| c.mesh.as_ref().and_then(|m| m.as_deref()).and_then(&load)).collect();
        Tree { components, parents, root, meshes }
    }

    fn resolve(&self, index: usize) -> Option<Resolved> {
        let mut transform = Transform::IDENTITY;
        let mut current = index;
        for _ in 0..MAX_DEPTH {
            let component = &self.components[current];
            if Some(current) == self.root {
                let scale = component.transform().scale;
                return Some(Resolved { attached: None, transform: Transform { scale, ..Transform::IDENTITY }.then(&transform) });
            }
            transform = component.transform().then(&transform);
            let Some(parent) = self.parents[current] else {
                return (component.parent.is_none() || component.socket.is_none()).then_some(Resolved { attached: None, transform });
            };
            if let Some(socket) = &component.socket {
                let (_, host, is_static) = self.meshes[parent].as_ref()?;
                let found = host.sockets.iter().find(|s| s.name.eq_ignore_ascii_case(socket));
                if let Some(s) = found {
                    transform = Transform { translation: s.translation, rotation: s.rotation, scale: s.scale }.then(&transform);
                }
                if !is_static {
                    let bone = found.map(|s| &s.bone).or_else(|| host.bones.iter().map(|b| &b.name).find(|b| b.eq_ignore_ascii_case(socket)))?;
                    return Some(Resolved { attached: Some((parent, bone.clone())), transform });
                }
            }
            current = parent;
        }
        None
    }
}

pub fn leaders<'a>(components: &'a [Component], load: impl Fn(&str) -> Option<(String, &'a MeshData, bool)>) -> Vec<(String, String)> {
    let tree = Tree::new(components, load);
    let rigged = |i: usize| tree.meshes[i].as_ref().filter(|m| !m.2).map(|m| m.0.clone());
    let top_of = |index: usize| {
        let mut top = None;
        let mut current = index;
        for _ in 0..MAX_DEPTH {
            if components[current].socket.is_some() || !components[current].transform().near(&Transform::IDENTITY) {
                break;
            }
            let Some(parent) = tree.parents[current] else { break };
            top = rigged(parent).or(top);
            current = parent;
        }
        top
    };
    (0..components.len()).filter_map(|i| Some((rigged(i)?, top_of(i)?))).filter(|(part, leader)| part != leader).collect()
}

pub fn place_meshes<'a>(components: &'a [Component], load: impl Fn(&str) -> Option<(String, &'a MeshData, bool)>) -> Vec<MeshInstance> {
    let tree = Tree::new(components, load);
    let resolved: Vec<Option<Resolved>> = (0..components.len()).map(|i| tree.meshes[i].as_ref().and_then(|_| tree.resolve(i))).collect();
    let anchor = (0..components.len())
        .filter(|&i| tree.meshes[i].as_ref().is_some_and(|m| !m.2))
        .find_map(|i| resolved[i].as_ref().filter(|r| r.attached.is_none()))
        .map_or(Transform::IDENTITY, |r| r.transform);
    let hidden = |i: usize| components[i].hidden == Some(true);
    let mut order: Vec<usize> = (0..components.len()).filter(|&i| tree.meshes[i].is_some()).collect();
    order.sort_by_key(|&i| hidden(i));
    let mut kept: Vec<(usize, String)> = Vec::new();
    let mut keys: Vec<Option<String>> = vec![None; components.len()];
    for i in order {
        let path = &tree.meshes[i].as_ref().unwrap().0;
        let copies: Vec<&(usize, String)> = kept.iter().filter(|(k, _)| tree.meshes[*k].as_ref().unwrap().0 == *path).collect();
        let same = copies.iter().find(|(k, _)| match (&resolved[*k], &resolved[i]) {
            (Some(a), Some(b)) => a.attached == b.attached && a.transform.near(&b.transform),
            _ => true,
        });
        if let Some((_, key)) = same.copied().or(copies.first().copied().filter(|_| hidden(i))) {
            keys[i] = Some(key.clone());
            continue;
        }
        let key = if copies.is_empty() { path.clone() } else { format!("{}#{}", path, copies.len() + 1) };
        keys[i] = Some(key.clone());
        kept.push((i, key));
    }
    kept.into_iter()
        .map(|(i, key)| {
            let placement = resolved[i].as_ref().and_then(|r| match &r.attached {
                Some((host, bone)) => Some(Placement { host: keys[*host].clone(), bone: Some(bone.clone()), transform: r.transform }),
                None => {
                    let transform = r.transform.relative_to(&anchor);
                    (!transform.near(&Transform::IDENTITY)).then_some(Placement { host: None, bone: None, transform })
                }
            });
            let materials = components[i].materials.clone().unwrap_or_default();
            MeshInstance { key, path: tree.meshes[i].as_ref().unwrap().0.clone(), placement, copies: Vec::new(), materials, channels: components[i].channels.unwrap_or(DEFAULT_CHANNELS) }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skeletal_mesh::{Bone, Socket};

    fn component(name: &str, parent: Option<&str>, socket: Option<&str>, location: [f32; 3], mesh: Option<&str>) -> Component {
        Component {
            name: name.into(),
            parent: parent.map(Into::into),
            socket: socket.map(Into::into),
            location: Some(location),
            mesh: mesh.map(|m| Some(m.into())),
            ..Component::default()
        }
    }

    fn body() -> MeshData {
        let bone = |name: &str, parent| Bone { name: name.into(), parent, rotation: [0.0, 0.0, 0.0, 1.0], translation: [0.0; 3], scale: [1.0; 3] };
        let socket = Socket { name: "Grip".into(), bone: "hand".into(), rotation: [0.0, 0.0, 0.0, 1.0], translation: [0.0, 0.5, 0.0], scale: [1.0; 3] };
        MeshData { bones: vec![bone("root", -1), bone("hand", 0)], sockets: vec![socket], ..MeshData::default() }
    }

    fn place(components: &[Component]) -> Vec<MeshInstance> {
        let body = body();
        place_meshes(components, |path| (path != "missing").then(|| (path.to_string(), &body, path != "body")))
            .into_iter()
            .collect()
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4)
    }

    #[test]
    fn meshes_are_placed_relative_to_the_main_skeletal_mesh() {
        let mut main = component("Mesh", Some("Capsule"), None, [0.0, 0.0, -85.0], Some("body"));
        main.rotation = Some([0.0, -90.0, 0.0]);
        let list = [component("Capsule", None, None, [9.0, 9.0, 9.0], None), main, component("Crate", Some("Capsule"), None, [100.0, 0.0, 0.0], Some("crate"))];
        let placed = place(&list);
        assert_eq!(placed[0].placement, None);
        let crate_at = placed[1].placement.as_ref().unwrap();
        assert_eq!(crate_at.host, None);
        assert!(close(crate_at.transform.translation, [1.0, 0.85, 0.0]), "{:?}", crate_at.transform);
    }

    #[test]
    fn sockets_and_bones_attach_through_scene_components() {
        let list = [
            component("Mesh", None, None, [0.0; 3], Some("body")),
            component("Holder", Some("Mesh"), Some("grip"), [0.0, 0.0, 10.0], None),
            component("Sword", Some("Holder"), None, [0.0, 0.0, 20.0], Some("sword")),
            component("Shield", Some("Mesh"), Some("hand"), [0.0; 3], Some("shield")),
        ];
        let placed = place(&list);
        let sword = placed[1].placement.as_ref().unwrap();
        assert_eq!((sword.host.as_deref(), sword.bone.as_deref()), (Some("body"), Some("hand")));
        assert!(close(sword.transform.translation, [0.0, 0.8, 0.0]));
        assert_eq!(placed[2].placement.as_ref().unwrap().bone.as_deref(), Some("hand"));
    }

    #[test]
    fn static_mesh_sockets_offset_their_parts() {
        let list = [
            component("Root", None, None, [0.0; 3], None),
            component("Gun", Some("Root"), None, [0.0; 3], Some("gun")),
            component("Scope", Some("Gun"), Some("grip"), [0.0; 3], Some("scope")),
        ];
        let placed = place(&list);
        let scope = placed[1].placement.as_ref().unwrap();
        assert_eq!(scope.host, None);
        assert!(close(scope.transform.translation, [0.0, 0.5, 0.0]));
    }

    #[test]
    fn repeated_meshes_get_their_own_key_unless_they_coincide() {
        let mut hidden = component("D", Some("Root"), None, [3.0; 3], Some("lamp"));
        hidden.hidden = Some(true);
        let list = [
            component("Root", None, None, [0.0; 3], None),
            component("A", Some("Root"), None, [1.0; 3], Some("lamp")),
            component("B", Some("Root"), None, [2.0; 3], Some("lamp")),
            component("C", Some("Root"), None, [2.0; 3], Some("lamp")),
            hidden,
        ];
        assert_eq!(place(&list).iter().map(|p| p.key.as_str()).collect::<Vec<_>>(), ["lamp", "lamp#2"]);
    }

    #[test]
    fn unknown_hosts_leave_the_placement_open() {
        let list = [
            component("Mesh", None, None, [0.0; 3], Some("missing")),
            component("Hat", Some("Mesh"), Some("head"), [5.0; 3], Some("hat")),
            component("Lost", Some("Nowhere"), Some("head"), [5.0; 3], Some("lost")),
        ];
        assert!(place(&list).iter().all(|p| p.placement.is_none()));
    }

    #[test]
    fn override_materials_replace_the_slots_they_name() {
        let mut sword = component("Sword", None, None, [0.0; 3], Some("sword"));
        sword.materials = Some(vec![None, Some("gold".into())]);
        let slot = |name: &str| MaterialSlot { slot_name: name.into(), material: Some("iron".into()) };
        let dressed = place(&[sword])[0].dress(&[slot("grip"), slot("blade"), slot("gem")]);
        assert_eq!(dressed.iter().map(|s| s.material.as_deref().unwrap()).collect::<Vec<_>>(), ["iron", "gold", "iron"]);
    }

    #[test]
    fn derived_templates_only_replace_what_they_set() {
        let mut list = vec![component("Mesh", Some("Capsule"), Some("grip"), [1.0; 3], Some("body"))];
        put(&mut list, Component { name: "mesh".into(), mesh: Some(Some("other".into())), ..Component::default() });
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].mesh.clone(), list[0].location, list[0].socket.as_deref()), (Some(Some("other".into())), Some([1.0; 3]), Some("grip")));
    }
}
