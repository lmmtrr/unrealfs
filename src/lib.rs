#![allow(dead_code)]

pub mod acl;
pub mod animation;
pub mod blend_space;
pub mod bulk;
pub mod components;
pub mod data_table;
pub mod fog;
pub mod ground;
mod heads;
pub mod iostore;
mod known_types;
pub mod landscape;
pub mod lazy;
mod leader;
pub mod level;
pub mod light;
pub mod material;
pub mod montage;
pub mod pack;
pub mod package;
pub mod pak;
pub mod properties;
pub mod reader;
pub mod skeletal_mesh;
pub mod sound;
pub mod spine;
pub mod static_mesh;
pub mod texture;
pub mod unversioned;
pub mod usmap;
pub mod zen;

use level::{is_level, level_instances, Level, LevelPart};
use fog::LevelFog;
use light::{read_sky, LevelLight, LightKind, DEFAULT_CHANNELS};
use components::{leaders, place_meshes, read_components, MeshInstance, Transform};
use animation::{read_anim_contents, read_anim_info, read_animation, read_skeleton_bones, read_skeleton_pose, AnimInfo, SampledAnimation};
use blend_space::{blend, blend_info, read_blend_space, BlendAxis, BlendPart, BlendSample, BlendSpace};
use ground::{extent, read_layer_name, read_patches, Ground};
use material::{read_material, MaterialInfo, TextureParam};
use montage::{join_montage, montage_info, montage_length, read_montage, sequence_rate, Choice, Montage, Part, Segment};
use landscape::TEXTURE_REPEAT_QUADS;
use texture::{read_texture, DecodedTexture};
use package::Package;
use serde::Serialize;
use skeletal_mesh::{read_morph_targets, read_physics_bodies, read_skeletal_mesh, read_sockets, Bone, MeshData, Profile, Socket};
use static_mesh::read_static_mesh;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use usmap::Mappings;

#[derive(Default)]
struct PackageFiles {
    uasset: Option<Vec<u8>>,
    uexp: Option<Vec<u8>>,
    ubulk: Option<Vec<u8>>,
    uptnl: Option<Vec<u8>>,
}

#[derive(Serialize)]
pub struct MeshEntry {
    pub path: String,
    pub name: String,
    pub is_static: bool,
}

#[derive(Serialize)]
pub struct AnimEntry {
    pub path: String,
    pub has_bone_tracks: bool,
    pub curves: Vec<String>,
    pub segments: usize,
    pub axes: Vec<BlendAxis>,
    pub choices: Vec<Choice>,
    #[serde(flatten)]
    pub info: AnimInfo,
}

fn joint_contents<'a>(sources: impl Iterator<Item = &'a Package>) -> (bool, Vec<String>) {
    let contents: Vec<_> = sources.filter_map(read_anim_contents).collect();
    let mut curves: Vec<String> = contents.iter().flat_map(|c| c.1.iter().cloned()).collect();
    curves.sort();
    curves.dedup();
    (contents.iter().any(|c| c.0), curves)
}

fn split_package_path(path: &str) -> Option<(String, &'static str)> {
    let normalized = path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    for ext in ["uasset", "umap", "uexp", "ubulk", "uptnl"] {
        if lower.ends_with(&format!(".{}", ext)) {
            let stem = &normalized[..normalized.len() - ext.len() - 1];
            return Some((stem.to_string(), ext));
        }
    }
    None
}

fn find_package<'a>(packages: &'a BTreeMap<String, Package>, game_path: &str) -> Option<&'a Package> {
    let path = game_path.split('.').next().unwrap_or(game_path).to_ascii_lowercase();
    let wanted: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).rev().collect();
    let stem = *wanted.first()?;
    packages
        .iter()
        .filter_map(|(key, pkg)| {
            let key = key.to_ascii_lowercase();
            let have: Vec<&str> = key.split('/').rev().collect();
            if have.first() != Some(&stem) {
                return None;
            }
            let shared = wanted.iter().zip(&have).take_while(|(a, b)| a == b).count();
            Some((shared, pkg))
        })
        .max_by_key(|(shared, _)| *shared)
        .map(|(_, pkg)| pkg)
}

pub fn is_mappings_file(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".usmap")
}

pub fn is_unreal_file(path: &str) -> bool {
    split_package_path(path).is_some() || is_mappings_file(path)
}

pub fn package_files(uasset: &Path) -> Vec<PathBuf> {
    let _ = lazy::ensure(uasset);
    let mut out = vec![uasset.to_path_buf()];
    for ext in ["uexp", "ubulk", "uptnl"] {
        let p = uasset.with_extension(ext);
        if p.is_file() {
            out.push(p);
        }
    }
    out
}

pub fn read_package_files(name: &str, uasset: &Path) -> Vec<(String, Vec<u8>)> {
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    if let Some(Ok(files)) = lazy::read(uasset) {
        return files.into_iter().filter_map(|(p, bytes)| Some((format!("{}.{}", stem, p.extension()?.to_string_lossy()), bytes))).collect();
    }
    package_files(uasset)
        .into_iter()
        .filter_map(|p| {
            let ext = p.extension()?.to_string_lossy().into_owned();
            std::fs::read(&p).ok().map(|bytes| (format!("{}.{}", stem, ext), bytes))
        })
        .collect()
}

pub fn find_mappings(dir: &Path, depth: usize) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        let is_dir = e.file_type().is_ok_and(|t| if t.is_symlink() { p.is_dir() } else { t.is_dir() });
        if is_dir {
            dirs.push(p);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("usmap")) {
            return Some(p);
        }
    }
    if depth == 0 {
        return None;
    }
    dirs.iter().find_map(|d| find_mappings(d, depth - 1))
}

#[derive(Default)]
pub struct UeEnvironment {
    pending: BTreeMap<String, PackageFiles>,
    packages: BTreeMap<String, Package>,
    errors: Vec<String>,
    meshes: HashMap<String, MeshData>,
    landscapes: Vec<String>,
    grounds: HashMap<String, Ground>,
    last_profile: Option<Profile>,
    mappings: Option<Arc<Mappings>>,
}

impl UeEnvironment {
    pub fn add_file(&mut self, path: &str, data: Vec<u8>) -> bool {
        if is_mappings_file(path) {
            match Mappings::parse(&data) {
                Ok(mappings) => self.set_mappings(mappings),
                Err(e) => self.errors.push(format!("{}: {}", path, e)),
            }
            return true;
        }
        let Some((key, ext)) = split_package_path(path) else {
            return false;
        };
        let entry = self.pending.entry(key).or_default();
        match ext {
            "uasset" | "umap" => entry.uasset = Some(data),
            "uexp" => entry.uexp = Some(data),
            "uptnl" => entry.uptnl = Some(data),
            _ => entry.ubulk = Some(data),
        }
        true
    }

    fn parse_pending(&mut self) {
        let keys: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, f)| f.uexp.is_some() && f.uasset.is_some() || f.uasset.as_deref().is_some_and(Package::has_embedded_exports))
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            let files = self.pending.remove(&key).unwrap();
            let uasset = files.uasset.unwrap();
            let parsed = match files.uexp {
                Some(uexp) => Package::parse(&key, &uasset, uexp, files.ubulk),
                None => Package::parse_embedded(&key, &uasset, files.ubulk),
            };
            match parsed {
                Ok(mut pkg) => {
                    pkg.uptnl = files.uptnl;
                    pkg.mappings = self.mappings.clone();
                    self.packages.insert(key, pkg);
                }
                Err(e) => self.errors.push(format!("{}: {}", key, e)),
            }
        }
    }

    pub fn set_mappings(&mut self, mappings: Mappings) {
        let mappings = Arc::new(mappings);
        for pkg in self.packages.values_mut() {
            pkg.mappings = Some(mappings.clone());
        }
        self.mappings = Some(mappings);
        self.meshes.clear();
    }

    pub fn has_mappings(&self) -> bool {
        self.mappings.is_some()
    }

    pub fn needs_mappings(&mut self) -> bool {
        self.parse_pending();
        self.mappings.is_none() && self.packages.values().any(|p| p.unversioned_properties)
    }

    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    pub fn mesh(&self, path: &str) -> Option<&MeshData> {
        self.meshes.get(path)
    }

    pub fn sockets(&mut self) -> Vec<Socket> {
        self.parse_pending();
        self.packages.values().flat_map(read_sockets).filter(|s| !s.bone.is_empty()).collect()
    }

    pub fn meshes(&mut self) -> Vec<MeshEntry> {
        self.parse_pending();
        let mut out = Vec::new();
        for (path, pkg) in &self.packages {
            for export in &pkg.exports {
                let class = pkg.export_class_name(export);
                if matches!(class, Some("SkeletalMesh" | "StaticMesh")) {
                    out.push(MeshEntry {
                        path: path.clone(),
                        name: export.object_name.clone(),
                        is_static: class == Some("StaticMesh"),
                    });
                }
            }
        }
        out
    }

    pub fn material_info(&mut self, game_path: &str) -> Option<material::MaterialInfo> {
        self.parse_pending();
        if let Some(ground) = self.grounds.get(game_path) {
            let textures = vec![TextureParam { name: "BaseColor".to_string(), texture: game_path.to_string() }];
            return Some(MaterialInfo { textures, ..ground.info.clone() });
        }
        let packages = &self.packages;
        find_package(packages, game_path).and_then(|pkg| read_material(pkg, |p| find_package(packages, p)))
    }

    pub fn package_size(&mut self, game_path: &str) -> Option<usize> {
        self.parse_pending();
        find_package(&self.packages, game_path).map(|pkg| pkg.uexp.len() + pkg.ubulk.as_ref().map_or(0, |b| b.len()))
    }

    pub fn texture(&mut self, game_path: &str) -> Result<DecodedTexture, String> {
        self.parse_pending();
        if let Some(ground) = self.grounds.get(game_path) {
            let load = |p: &str| read_texture(find_package(&self.packages, p)?).ok();
            return ground.paint(load).ok_or_else(|| format!("{}: a layer texture is missing", game_path));
        }
        let pkg = find_package(&self.packages, game_path).ok_or_else(|| format!("{} is not loaded", game_path))?;
        read_texture(pkg).map_err(|e| format!("{}: {}", game_path, e))
    }

    pub fn animation_list(&mut self) -> Vec<AnimEntry> {
        self.parse_pending();
        self.packages
            .iter()
            .filter_map(|(path, pkg)| {
                if let Some(montage) = read_montage(pkg) {
                    return self.montage_entry(path, montage);
                }
                if let Some(space) = read_blend_space(pkg) {
                    return self.blend_entry(path, space);
                }
                let info = read_anim_info(pkg).ok()?;
                let (has_bone_tracks, curves) = read_anim_contents(pkg).unwrap_or_default();
                Some(AnimEntry { path: path.clone(), has_bone_tracks, curves, segments: 0, axes: Vec::new(), choices: Vec::new(), info })
            })
            .collect()
    }

    fn montage_sources(&self, montage: &Montage, slot: usize) -> Vec<(Segment, &Package)> {
        let resolve = |s: &Segment| {
            let pkg = find_package(&self.packages, &s.animation)?;
            read_anim_info(pkg).ok()?;
            Some((Segment { rate: s.rate * sequence_rate(pkg), ..s.clone() }, pkg))
        };
        let order = montage.slots.get(slot).into_iter().chain(&montage.slots);
        order.map(|s| s.segments.iter().filter_map(resolve).collect::<Vec<_>>()).find(|s| !s.is_empty()).unwrap_or_default()
    }

    fn montage_entry(&self, path: &str, montage: Montage) -> Option<AnimEntry> {
        let sources = self.montage_sources(&montage, 0);
        let flow = montage.flow(&[], montage_length(sources.iter().map(|s| &s.0)));
        let choices = montage.choices();
        let infos: Vec<AnimInfo> = sources.iter().map(|(_, pkg)| read_anim_info(pkg)).collect::<Result<_, _>>().ok()?;
        let info = montage_info(&montage.name, montage.skeleton, &sources.iter().map(|s| &s.0).zip(&infos).collect::<Vec<_>>(), &flow).ok()?;
        let (has_bone_tracks, curves) = joint_contents(sources.iter().map(|s| s.1));
        Some(AnimEntry { path: path.to_string(), has_bone_tracks, curves, segments: sources.len(), axes: Vec::new(), choices, info })
    }

    fn blend_source(&self, sample: &BlendSample) -> Option<(f32, &Package)> {
        let pkg = find_package(&self.packages, &sample.animation)?;
        read_anim_info(pkg).ok()?;
        Some((sample.rate * sequence_rate(pkg), pkg))
    }

    fn blend_entry(&self, path: &str, space: BlendSpace) -> Option<AnimEntry> {
        let mut seen = HashSet::new();
        let sources: Vec<_> = space.samples.iter().filter(|s| seen.insert(&s.animation)).filter_map(|s| self.blend_source(s)).collect();
        let infos: Vec<AnimInfo> = sources.iter().map(|(_, pkg)| read_anim_info(pkg)).collect::<Result<_, _>>().ok()?;
        let info = blend_info(&space.name, space.skeleton, &sources.iter().zip(&infos).map(|(s, i)| (1.0, s.0, i)).collect::<Vec<_>>()).ok()?;
        let (has_bone_tracks, curves) = joint_contents(sources.iter().map(|s| s.1));
        Some(AnimEntry { path: path.to_string(), has_bone_tracks, curves, segments: sources.len(), axes: space.axes, choices: Vec::new(), info })
    }

    fn sample_blend(&self, space: BlendSpace, at: &[f32]) -> Result<SampledAnimation, String> {
        let mut parts = Vec::new();
        for (i, weight) in space.weights(at) {
            let Some((rate, pkg)) = self.blend_source(&space.samples[i]) else { continue };
            parts.push(BlendPart { weight, rate, source: self.sample_source(pkg, &space.skeleton)? });
        }
        let rest = space.skeleton.as_deref().map(|s| self.skeleton_pose(s)).unwrap_or_default();
        blend(&space.name, space.skeleton, &parts, &rest)
    }

    fn sample_source(&self, pkg: &Package, fallback: &Option<String>) -> Result<SampledAnimation, String> {
        let info = read_anim_info(pkg)?;
        let skeleton = info.skeleton.or_else(|| fallback.clone()).ok_or("animation has no skeleton")?;
        read_animation(pkg, &self.skeleton_bone_names(&skeleton)?).map_err(|e| format!("{}: {}", info.name, e))
    }

    fn sample_montage(&self, montage: Montage, at: &[f32]) -> Result<SampledAnimation, String> {
        let mut parts = Vec::new();
        for (segment, pkg) in self.montage_sources(&montage, montage.slot(at)) {
            let source = self.sample_source(pkg, &montage.skeleton)?;
            parts.push(Part { segment, source });
        }
        let rest = montage.skeleton.as_deref().map(|s| self.skeleton_pose(s)).unwrap_or_default();
        let flow = montage.flow(at, montage_length(parts.iter().map(|p| &p.segment)));
        join_montage(&montage.name, montage.skeleton, &parts, &flow, &rest)
    }

    fn skeleton_pose(&self, skeleton: &str) -> Vec<Bone> {
        let wanted = skeleton.rsplit('/').next();
        let mesh = self.meshes.values().find(|m| m.skeleton.as_deref().and_then(|s| s.rsplit(['/', '.']).next()) == wanted);
        let own = || find_package(&self.packages, skeleton).and_then(|pkg| read_skeleton_pose(pkg).ok());
        mesh.map(|m| m.bones.clone()).or_else(own).unwrap_or_default()
    }

    fn skeleton_bone_names(&self, skeleton: &str) -> Result<Vec<String>, String> {
        if let Some(pkg) = find_package(&self.packages, skeleton) {
            return read_skeleton_bones(pkg);
        }
        let wanted = skeleton.rsplit('/').next().unwrap_or(skeleton);
        self.meshes
            .values()
            .find(|m| m.skeleton.as_deref().and_then(|s| s.rsplit(['/', '.']).next()) == Some(wanted))
            .map(|m| m.bones.iter().map(|b| b.name.clone()).collect())
            .ok_or_else(|| format!("skeleton {} is not loaded", wanted))
    }

    pub fn sample_animation(&mut self, path: &str, at: &[f32]) -> Result<SampledAnimation, String> {
        self.parse_pending();
        let pkg = self.packages.get(path).ok_or_else(|| format!("package {} not loaded", path))?;
        if let Some(montage) = read_montage(pkg) {
            return self.sample_montage(montage, at);
        }
        if let Some(space) = read_blend_space(pkg) {
            return self.sample_blend(space, at);
        }
        let info = read_anim_info(pkg)?;
        let skeleton = info.skeleton.as_deref().ok_or("animation has no skeleton")?;
        let bones = self.skeleton_bone_names(skeleton)?;
        let pkg = &self.packages[path];
        read_animation(pkg, &bones).map_err(|e| format!("{}: {}", path, e))
    }

    pub fn mesh_instances(&mut self, root: &str) -> Vec<MeshInstance> {
        self.parse_pending();
        if let Some(instances) = self.level_instances(root) {
            return instances;
        }
        let Some(pkg) = split_package_path(root).and_then(|(key, _)| self.packages.get(&key)) else {
            return Vec::new();
        };
        let components = read_components(pkg, |p| find_package(&self.packages, p));
        let mut instances = place_meshes(&components, |p| {
            let pkg = find_package(&self.packages, p)?;
            let is_static = !pkg.exports.iter().any(|e| pkg.export_class_name(e) == Some("SkeletalMesh"));
            Some((pkg.path.clone(), self.meshes.get(&pkg.path)?, is_static))
        });
        if pkg.lacks_mappings() {
            let mut meshes: Vec<(&str, &MeshData)> = self.meshes.iter().filter(|(_, m)| !m.bones.is_empty()).map(|(path, m)| (path.as_str(), m)).collect();
            meshes.sort_by_key(|(path, _)| *path);
            heads::seat_heads(&mut instances, &meshes);
        }
        instances
    }

    fn leaders_of(&self, root: &str) -> Vec<(String, String)> {
        let Some(pkg) = split_package_path(root).and_then(|(key, _)| self.packages.get(&key)).filter(|p| !is_level(p)) else {
            return Vec::new();
        };
        let rigged = |path: &str| self.meshes.get(path).is_some_and(|m| !m.bones.is_empty());
        if rigged(&pkg.path) {
            let mut parts: Vec<&String> = self.meshes.keys().filter(|path| **path != pkg.path && rigged(path)).collect();
            parts.sort();
            return parts.into_iter().map(|path| (path.clone(), pkg.path.clone())).collect();
        }
        let components = read_components(pkg, |p| find_package(&self.packages, p));
        leaders(&components, |p| {
            let pkg = find_package(&self.packages, p)?;
            let mesh = self.meshes.get(&pkg.path)?;
            Some((pkg.path.clone(), mesh, mesh.bones.is_empty()))
        })
    }

    pub fn follow_leaders(&mut self, root: &str) {
        self.parse_pending();
        for (part, leader) in self.leaders_of(root) {
            let Some(mut mesh) = self.meshes.remove(&part) else { continue };
            if let Some(leader) = self.meshes.get(&leader) {
                leader::follow(&mut mesh, leader);
            }
            self.meshes.insert(part, mesh);
        }
    }

    fn level_of(&self, root: &str) -> Option<Level> {
        let pkg = split_package_path(root).and_then(|(key, _)| self.packages.get(&key)).filter(|p| is_level(p))?;
        let found = RefCell::new(HashMap::new());
        Some(Level::read(pkg, |p| *found.borrow_mut().entry(p.to_string()).or_insert_with(|| find_package(&self.packages, p))))
    }

    pub fn level_meshes(&mut self, root: &str) -> Option<HashSet<String>> {
        self.parse_pending();
        let level = self.level_of(root)?;
        let used: HashSet<&str> = level.meshes().collect();
        Some(used.into_iter().filter_map(|p| Some(find_package(&self.packages, p)?.path.clone())).collect())
    }

    pub fn load_landscapes(&mut self, root: &str) -> Vec<MeshEntry> {
        self.parse_pending();
        let Some(mut level) = self.level_of(root) else { return Vec::new() };
        let Some((key, _)) = split_package_path(root) else { return Vec::new() };
        let grounds = level.landscapes(&self.packages[&key], |p| find_package(&self.packages, p));
        let mut out = Vec::new();
        for mut mesh in grounds {
            let path = format!("{}:{}", key, mesh.name);
            if let Some(ground) = self.ground_of(&key, &mesh) {
                let ((left, top), (across, down)) = extent(&ground.patches);
                for uv in mesh.uvs.chunks_exact_mut(2) {
                    uv[0] = (uv[0] * TEXTURE_REPEAT_QUADS - left as f32) / across as f32;
                    uv[1] = (uv[1] * TEXTURE_REPEAT_QUADS - top as f32) / down as f32;
                }
                mesh.materials[0].material = Some(path.clone());
                self.grounds.insert(path.clone(), ground);
            }
            out.push(MeshEntry { path: path.clone(), name: mesh.name.clone(), is_static: true });
            self.landscapes.push(path.clone());
            self.meshes.insert(path, mesh);
        }
        out
    }

    pub fn level_fog(&mut self, root: &str) -> Option<LevelFog> {
        self.parse_pending();
        let mut level = self.level_of(root)?;
        let (key, _) = split_package_path(root)?;
        level.fog(&self.packages[&key], |p| find_package(&self.packages, p))
    }

    pub fn level_lights(&mut self, root: &str) -> Vec<LevelLight> {
        self.parse_pending();
        let Some(mut level) = self.level_of(root) else { return Vec::new() };
        let Some((key, _)) = split_package_path(root) else { return Vec::new() };
        let mut lights = level.lights(&self.packages[&key], |p| find_package(&self.packages, p));
        for light in lights.iter_mut().filter(|l| l.kind == LightKind::Sky) {
            light.sky = Some(read_sky(light.cubemap.as_deref().and_then(|p| find_package(&self.packages, p)), light.ground));
        }
        lights
    }

    fn ground_of(&self, key: &str, mesh: &MeshData) -> Option<Ground> {
        let find = |p: &str| find_package(&self.packages, p);
        let info = read_material(find(mesh.materials.first()?.material.as_deref()?)?, find)?;
        let ground = Ground::new(read_patches(&self.packages[key], &mesh.name, |p| read_layer_name(find(p)?))?, info)?;
        ground.tiles.values().all(|t| find(&t.texture).is_some()).then_some(ground)
    }

    fn level_instances(&self, root: &str) -> Option<Vec<MeshInstance>> {
        let level = self.level_of(root)?;
        let found = RefCell::new(HashMap::new());
        let mut parts = level.place(|p| {
            let path: Option<String> = found.borrow_mut().entry(p.to_string()).or_insert_with(|| find_package(&self.packages, p).map(|pkg| pkg.path.clone())).clone();
            path.and_then(|path| self.meshes.get(&path).map(|mesh| (path, mesh)))
        });
        parts.extend(self.landscapes.iter().map(|path| LevelPart { path: path.clone(), materials: Vec::new(), transforms: vec![Transform::IDENTITY], channels: DEFAULT_CHANNELS }));
        Some(level_instances(parts, |path| self.meshes.get(path).is_some_and(|m| m.bones.is_empty())))
    }

    pub fn load_mesh(&mut self, path: &str) -> Result<&MeshData, String> {
        if !self.meshes.contains_key(path) {
            let pkg = self.packages.get(path).ok_or_else(|| format!("package {} not loaded", path))?;
            let export = pkg
                .exports
                .iter()
                .find(|e| matches!(pkg.export_class_name(e), Some("SkeletalMesh" | "StaticMesh")))
                .ok_or_else(|| format!("{} has no SkeletalMesh or StaticMesh export", path))?;
            if pkg.export_class_name(export) == Some("StaticMesh") {
                let mut mesh = read_static_mesh(pkg, export).map_err(|e| format!("{}: {}", path, e))?;
                mesh.sockets = read_sockets(pkg);
                self.meshes.insert(path.to_string(), mesh);
                return Ok(&self.meshes[path]);
            }
            let mut candidates = Profile::candidates(pkg.is_ue5);
            if let Some((4, minor, _)) = pkg.engine_version() {
                candidates.sort_by_key(|p| p.minor != minor as u32);
            }
            if let Some(last) = self.last_profile {
                candidates.retain(|p| *p != last);
                candidates.insert(0, last);
            }
            let mut first_error = None;
            let mut result = None;
            for profile in candidates {
                match read_skeletal_mesh(pkg, export, profile) {
                    Ok(mesh) => {
                        result = Some(mesh);
                        break;
                    }
                    Err(e) => {
                        first_error.get_or_insert(format!("{}: {}", profile.label(), e));
                    }
                }
            }
            let mut mesh = result.ok_or_else(|| {
                format!("could not read {} with any supported engine version ({})", path, first_error.unwrap_or_default())
            })?;
            mesh.sockets = read_sockets(pkg);
            mesh.morphs = read_morph_targets(pkg, mesh.lod_index, mesh.positions.len() / 3);
            if let Some(physics_pkg) = mesh.physics_asset.as_deref().and_then(|p| find_package(&self.packages, p)) {
                mesh.physics_bones = read_physics_bodies(physics_pkg);
            }
            if let Some(skeleton_pkg) = mesh.skeleton.as_deref().and_then(|s| find_package(&self.packages, s)) {
                mesh.sockets.extend(read_sockets(skeleton_pkg));
            }
            self.last_profile = mesh.profile;
            self.meshes.insert(path.to_string(), mesh);
        }
        Ok(&self.meshes[path])
    }
}
