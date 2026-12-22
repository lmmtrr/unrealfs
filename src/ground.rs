use crate::landscape::int;
use crate::material::MaterialInfo;
use crate::package::Package;
use crate::properties::{prop_name, prop_object, read_object_header, PropValue, Properties};
use crate::reader::Reader;
use crate::texture::{read_texture_export, DecodedTexture};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};

const MAX_SIZE: usize = 4096;
const MAX_PIXELS_PER_QUAD: usize = 32;
const DEFAULT_REPEAT: f32 = 0.25;
const COLOR_WORDS: &[&str] = &["basecolor", "base_color", "diffuse", "albedo", "color", "colour", "_bc", "_d"];
const TEXTURE_WORDS: &[&str] = &["texture", "tex", "map"];

pub struct Patch {
    pub base: (i32, i32),
    pub quads: usize,
    pub subsections: usize,
    pub layers: Vec<Option<String>>,
    pub size: usize,
    pub weights: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub texture: String,
    pub repeat: [f32; 2],
}

pub struct Ground {
    pub patches: Vec<Patch>,
    pub tiles: BTreeMap<String, Tile>,
    pub info: MaterialInfo,
}

fn read_weights(pkg: &Package, props: &Properties, count: usize) -> Option<(usize, Vec<Vec<u8>>)> {
    let Some(PropValue::Array(list)) = props.get("MobileWeightmapTextures") else { return None };
    let textures: Vec<DecodedTexture> = list
        .iter()
        .map(|t| match t {
            PropValue::Object(i) if *i > 0 => read_texture_export(pkg, pkg.exports.get(*i as usize - 1)?).ok(),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let size = textures.first()?.width;
    if size == 0 || textures.iter().any(|t| (t.width, t.height) != (size, size)) {
        return None;
    }
    let channel = |t: &DecodedTexture, c: usize| t.rgba.chunks_exact(4).map(|px| px[c]).collect::<Vec<u8>>();
    let weights = (0..count)
        .map(|k| match (textures.len(), k) {
            (1, 0 | 1) => Some(channel(&textures[0], k)),
            (1, 2) => Some(textures[0].rgba.chunks_exact(4).map(|px| 255 - px[0].saturating_add(px[1])).collect()),
            _ => textures.get(1 + k / 4).map(|t| channel(t, k % 4)),
        })
        .collect::<Option<_>>()?;
    Some((size, weights))
}

pub fn read_patches(pkg: &Package, owner: &str, layer_name: impl Fn(&str) -> Option<String>) -> Option<Vec<Patch>> {
    let mut patches = Vec::new();
    for export in pkg.exports.iter().filter(|e| pkg.export_class_name(e) == Some("LandscapeComponent")) {
        if pkg.object_name(export.outer_index) != Some(owner) {
            continue;
        }
        let props = read_object_header(pkg, export, &mut Reader::new(pkg.export_data(export).ok()?)).ok()?;
        let Some(PropValue::Array(allocations)) = props.get("WeightmapLayerAllocations") else { continue };
        let layers: Vec<Option<String>> = allocations
            .iter()
            .map(|a| match a {
                PropValue::Struct(a) => pkg.import_path(prop_object(a, "LayerInfo")).and_then(|p| layer_name(&p)),
                _ => None,
            })
            .collect();
        let (size, weights) = read_weights(pkg, &props, layers.len())?;
        patches.push(Patch {
            base: (int(&props, "SectionBaseX"), int(&props, "SectionBaseY")),
            quads: usize::try_from(int(&props, "ComponentSizeQuads")).ok().filter(|q| *q > 0)?,
            subsections: int(&props, "NumSubsections").max(1) as usize,
            layers,
            size,
            weights,
        });
    }
    Some(patches).filter(|p| !p.is_empty())
}

pub fn read_layer_name(pkg: &Package) -> Option<String> {
    let export = pkg.exports.iter().find(|e| pkg.export_class_name(e) == Some("LandscapeLayerInfoObject"))?;
    prop_name(&read_object_header(pkg, export, &mut Reader::new(pkg.export_data(export).ok()?)).ok()?, "LayerName")
}

fn color_stem(param: &str) -> Option<&str> {
    let mut rest = param;
    let cut = |rest: &mut &str, words: &[&str]| {
        let lower = rest.to_ascii_lowercase();
        let found = words.iter().find(|w| lower.ends_with(*w));
        if let Some(w) = found {
            *rest = &rest[..rest.len() - w.len()];
        }
        found.is_some()
    };
    if cut(&mut rest, TEXTURE_WORDS) {
        rest = rest.trim_end_matches(['_', ' ']);
    }
    let named = cut(&mut rest, COLOR_WORDS);
    let stem = rest.trim_end_matches(['_', ' ']);
    (named && !stem.is_empty()).then_some(stem)
}

fn marker(name: &str) -> Option<String> {
    let digits = name.len() - name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if digits > 0 {
        return Some(name[name.len() - digits..].trim_start_matches('0').to_string());
    }
    let mut back = name.chars().rev();
    let last = back.next().filter(char::is_ascii_uppercase)?;
    back.next().is_none_or(|c| !c.is_ascii_uppercase()).then(|| last.to_string())
}

pub fn match_tiles<'a>(layers: impl Iterator<Item = &'a str>, info: &MaterialInfo) -> Option<BTreeMap<String, Tile>> {
    let stems: Vec<(&str, &str)> = info.textures.iter().filter_map(|t| Some((color_stem(&t.name)?, t.texture.as_str()))).collect();
    let scalar = |stem: &str, axis: &str| {
        let wanted = format!("{stem}_{axis}");
        info.scalars.iter().find(|s| s.name.eq_ignore_ascii_case(&wanted)).map(|s| s.value).filter(|v| v.is_finite() && *v > 0.0)
    };
    layers
        .map(|layer| {
            let same = stems.iter().find(|s| s.0.eq_ignore_ascii_case(layer));
            let marked = || {
                let wanted = marker(layer)?;
                let mut found = stems.iter().filter(|s| marker(s.0).as_ref() == Some(&wanted));
                found.next().filter(|_| found.next().is_none())
            };
            let (stem, texture) = same.or_else(marked)?;
            let repeat = ["U", "V"].map(|axis| scalar(stem, axis).unwrap_or(DEFAULT_REPEAT));
            Some((layer.to_string(), Tile { texture: texture.to_string(), repeat }))
        })
        .collect()
}

struct Shrunk {
    width: usize,
    height: usize,
    pixels: Vec<[f32; 3]>,
}

impl Shrunk {
    fn new(source: &DecodedTexture, width: usize, height: usize, linear: &[f32; 256]) -> Self {
        let (width, height) = (width.clamp(1, source.width), height.clamp(1, source.height));
        let pixels = (0..width * height)
            .into_par_iter()
            .map(|i| {
                let span = |k: usize, from: usize, to: usize| k * from / to..((k + 1) * from).div_ceil(to);
                let (xs, ys) = (span(i % width, source.width, width), span(i / width, source.height, height));
                let count = (xs.len() * ys.len()) as f32;
                let mut sum = [0.0; 3];
                for y in ys {
                    for x in xs.clone() {
                        let at = (y * source.width + x) * 4;
                        (0..3).for_each(|c| sum[c] += linear[source.rgba[at + c] as usize]);
                    }
                }
                sum.map(|v| v / count)
            })
            .collect();
        Shrunk { width, height, pixels }
    }

    fn at(&self, u: f32, v: f32) -> [f32; 3] {
        let (x, y) = (u * self.width as f32 - 0.5, v * self.height as f32 - 0.5);
        let (fx, fy) = (x - x.floor(), y - y.floor());
        let get = |dx: i64, dy: i64| {
            let px = (x.floor() as i64 + dx).rem_euclid(self.width as i64) as usize;
            let py = (y.floor() as i64 + dy).rem_euclid(self.height as i64) as usize;
            self.pixels[py * self.width + px]
        };
        let (a, b, c, d) = (get(0, 0), get(1, 0), get(0, 1), get(1, 1));
        std::array::from_fn(|k| (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy)
    }
}

impl Patch {
    fn texel(&self, quad: f32) -> f32 {
        let span = self.quads / self.subsections;
        let section = ((quad / span as f32) as usize).min(self.subsections - 1);
        let texels = (self.subsections * (span + 1)) as f32;
        ((section * (span + 1)) as f32 + quad - (section * span) as f32 + 0.5) / texels * self.size as f32 - 0.5
    }

    fn weight(&self, layer: usize, x: f32, y: f32) -> f32 {
        let last = (self.size - 1) as f32;
        let (x, y) = (x.clamp(0.0, last), y.clamp(0.0, last));
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.size - 1), (y0 + 1).min(self.size - 1));
        let get = |x: usize, y: usize| self.weights[layer][y * self.size + x] as f32;
        let (fx, fy) = (x.fract(), y.fract());
        (get(x0, y0) * (1.0 - fx) + get(x1, y0) * fx) * (1.0 - fy) + (get(x0, y1) * (1.0 - fx) + get(x1, y1) * fx) * fy
    }
}

pub fn extent(patches: &[Patch]) -> ((i32, i32), (usize, usize)) {
    let min = patches.iter().fold((i32::MAX, i32::MAX), |m, p| (m.0.min(p.base.0), m.1.min(p.base.1)));
    let max = patches.iter().fold((i32::MIN, i32::MIN), |m, p| (m.0.max(p.base.0 + p.quads as i32), m.1.max(p.base.1 + p.quads as i32)));
    (min, ((max.0 - min.0) as usize, (max.1 - min.1) as usize))
}

impl Ground {
    pub fn new(patches: Vec<Patch>, info: MaterialInfo) -> Option<Ground> {
        let mut names: Vec<&str> = Vec::new();
        for layer in patches.iter().flat_map(|p| &p.layers) {
            names.push(layer.as_deref()?);
        }
        names.sort_unstable();
        names.dedup();
        let tiles = match_tiles(names.into_iter(), &info)?;
        Some(Ground { patches, tiles, info })
    }

    pub fn paint(&self, load: impl Fn(&str) -> Option<DecodedTexture>) -> Option<DecodedTexture> {
        let ((left, top), (across, down)) = extent(&self.patches);
        let scale = (MAX_SIZE / across.max(down)).clamp(1, MAX_PIXELS_PER_QUAD);
        let (width, height) = (across * scale, down * scale);
        let linear: [f32; 256] = std::array::from_fn(|i| (i as f32 / 255.0).powf(2.2));
        let mut tiles = HashMap::new();
        for (name, tile) in &self.tiles {
            let size = tile.repeat.map(|r| (scale as f32 / r).ceil().min(MAX_SIZE as f32) as usize);
            tiles.insert(name.as_str(), (Shrunk::new(&load(&tile.texture)?, size[0], size[1], &linear), tile.repeat));
        }
        let mut rgba = vec![255u8; width * height * 4];
        rgba.par_chunks_exact_mut(width * 4).enumerate().for_each(|(row, line)| {
            let y = (row as f32 + 0.5) / scale as f32;
            for patch in &self.patches {
                let (px, py) = ((patch.base.0 - left) as usize, (patch.base.1 - top) as usize);
                if !(py..py + patch.quads).contains(&(row / scale)) {
                    continue;
                }
                let v = patch.texel(y - py as f32);
                let layers: Vec<_> = patch.layers.iter().map(|l| &tiles[l.as_deref().unwrap_or_default()]).collect();
                for column in px * scale..(px + patch.quads) * scale {
                    let x = (column as f32 + 0.5) / scale as f32;
                    let u = patch.texel(x - px as f32);
                    let (mut color, mut total) = ([0.0f32; 3], 0.0);
                    for (i, (tile, repeat)) in layers.iter().enumerate() {
                        let weight = patch.weight(i, u, v);
                        if weight > 0.0 {
                            let c = tile.at((x + left as f32) * repeat[0], (y + top as f32) * repeat[1]);
                            (0..3).for_each(|k| color[k] += c[k] * weight);
                            total += weight;
                        }
                    }
                    if total > 0.0 {
                        (0..3).for_each(|k| line[column * 4 + k] = ((color[k] / total).powf(1.0 / 2.2) * 255.0).round() as u8);
                    }
                }
            }
        });
        Some(DecodedTexture { width, height, format: "RGBA8".into(), rgba })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::material::{ScalarParam, TextureParam};

    fn info(textures: &[&str]) -> MaterialInfo {
        MaterialInfo {
            textures: textures.iter().map(|t| TextureParam { name: t.to_string(), texture: format!("/g/{t}") }).collect(),
            scalars: vec![ScalarParam { name: "PartB_U".into(), value: 0.5 }],
            ..MaterialInfo::default()
        }
    }

    #[test]
    fn layers_find_their_texture_by_name_or_trailing_letter() {
        let info = info(&["PartA_Diffuse", "PartA_Normal", "PartB_Diffuse", "Moss_BaseColorMap"]);
        let tiles = match_tiles(["LayerB", "moss"].into_iter(), &info).unwrap();
        assert_eq!(tiles["LayerB"], Tile { texture: "/g/PartB_Diffuse".into(), repeat: [0.5, 0.25] });
        assert_eq!(tiles["moss"].texture, "/g/Moss_BaseColorMap");
        assert!(match_tiles(["LayerC"].into_iter(), &info).is_none());
    }

    #[test]
    fn an_ambiguous_letter_matches_nothing() {
        assert!(match_tiles(["LayerA"].into_iter(), &info(&["PartA_Diffuse", "OtherA_Diffuse"])).is_none());
    }

    #[test]
    fn numbers_match_without_padding() {
        assert_eq!((marker("Layer01"), marker("Tile1")), (Some("1".into()), Some("1".into())));
        assert_eq!((marker("Grass"), marker("RGB")), (None, None));
    }

    fn patch(base: (i32, i32), first: u8) -> Patch {
        Patch { base, quads: 2, subsections: 1, layers: vec![Some("LayerA".into()), Some("LayerB".into())], size: 1, weights: vec![vec![first], vec![255 - first]] }
    }

    #[test]
    fn patches_are_painted_where_they_lie() {
        let ground = Ground::new(vec![patch((-2, 0), 255), patch((0, 0), 0)], info(&["PartA_Color", "PartB_Color"])).unwrap();
        let plain = |v: u8| DecodedTexture { width: 1, height: 1, format: String::new(), rgba: vec![v, v, v, 255] };
        let out = ground.paint(|p| Some(plain(if p.ends_with("A_Color") { 200 } else { 50 }))).unwrap();
        assert_eq!((out.width, out.height), (128, 64));
        assert_eq!((out.rgba[0], out.rgba[127 * 4], out.rgba[3]), (200, 50, 255));
    }

    #[test]
    fn subsections_skip_their_doubled_edge() {
        let patch = Patch { quads: 62, subsections: 2, size: 64, ..patch((0, 0), 0) };
        assert_eq!((patch.texel(0.0), patch.texel(30.0), patch.texel(31.0), patch.texel(62.0)), (0.0, 30.0, 32.0, 63.0));
    }
}
