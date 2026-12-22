use crate::components::{export_at, read_props, Transform};
use crate::package::{ObjectExport, Package};
use crate::properties::{prop_bool, prop_object, read_object_header, PropValue, Properties};
use crate::reader::Reader;
use crate::skeletal_mesh::{convert_vector, MaterialSlot, MeshData, Section, UNIT_SCALE};
use std::collections::{BTreeMap, HashMap};

const HEIGHT_FIELD_TAG: &[u8] = b"NXS\x01HFHF";
const ROWS_AT: usize = 12;
const COLUMNS_AT: usize = 16;
const SAMPLES_AT: usize = 86;
const SAMPLE_SIZE: usize = 4;
const MAX_SIDE: usize = 1024;
const HEIGHT_SCALE: f32 = 1.0 / 128.0;
const HOLE_MATERIAL: u8 = 0x7f;
pub const TEXTURE_REPEAT_QUADS: f32 = 4.0;

struct HeightField {
    side: usize,
    heights: Vec<i16>,
    holes: Vec<bool>,
}

impl HeightField {
    fn find(data: &[u8]) -> Option<HeightField> {
        let at = data.windows(HEIGHT_FIELD_TAG.len()).position(|w| w == HEIGHT_FIELD_TAG)?;
        let field = &data[at..];
        let int = |at: usize| Some(u32::from_le_bytes(field.get(at..at + 4)?.try_into().ok()?) as usize);
        let side = int(ROWS_AT)?;
        if int(COLUMNS_AT)? != side || !(2..=MAX_SIDE).contains(&side) {
            return None;
        }
        let samples = field.get(SAMPLES_AT..SAMPLES_AT + side * side * SAMPLE_SIZE)?;
        let cells = || samples.chunks_exact(SAMPLE_SIZE);
        Some(HeightField {
            side,
            heights: cells().map(|c| i16::from_le_bytes([c[0], c[1]])).collect(),
            holes: cells().map(|c| c[2] & HOLE_MATERIAL == HOLE_MATERIAL).collect(),
        })
    }

    fn at(&self, x: usize, y: usize) -> usize {
        (self.side - 1 - x) * self.side + y
    }
}

pub(crate) fn int(props: &Properties, name: &str) -> i32 {
    match props.get(name) {
        Some(PropValue::Int(v)) => *v as i32,
        _ => 0,
    }
}

fn is_landscape(class: &str) -> bool {
    matches!(class, "Landscape" | "LandscapeProxy" | "LandscapeStreamingProxy")
}

#[derive(Default)]
struct Ground {
    vertices: HashMap<(i32, i32), u32>,
    grid: Vec<(f32, f32, f32)>,
    indices: Vec<u32>,
}

impl Ground {
    fn add(&mut self, field: &HeightField, base: (i32, i32), spacing: i32) {
        let last = field.side - 1;
        let mut ids = Vec::with_capacity(field.side * field.side);
        for y in 0..field.side {
            for x in 0..field.side {
                let key = (base.0 + x as i32 * spacing, base.1 + y as i32 * spacing);
                let height = field.heights[field.at(x, y)] as f32 * HEIGHT_SCALE;
                ids.push(*self.vertices.entry(key).or_insert_with(|| {
                    self.grid.push((key.0 as f32, key.1 as f32, height));
                    self.grid.len() as u32 - 1
                }));
            }
        }
        for y in 0..last {
            for x in 0..last {
                if field.holes[field.at(x + 1, y)] {
                    continue;
                }
                let [a, b, c, d] = [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)].map(|(x, y)| ids[y * field.side + x]);
                self.indices.extend([a, c, d, a, d, b]);
            }
        }
    }

    fn into_mesh(self, name: &str, material: Option<String>, place: &Transform) -> MeshData {
        let positions: Vec<[f32; 3]> = self.grid.iter().map(|&(x, y, z)| place.point(convert_vector(x, y, z).map(|v| v * UNIT_SCALE))).collect();
        let mirrored = place.scale.iter().product::<f32>() < 0.0;
        let indices: Vec<u32> = if mirrored { self.indices.chunks_exact(3).flat_map(|t| [t[0], t[2], t[1]]).collect() } else { self.indices };
        let mut normals = vec![[0f32; 3]; positions.len()];
        for t in indices.chunks_exact(3) {
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| positions[i as usize]);
            let (u, v): ([f32; 3], [f32; 3]) = (std::array::from_fn(|k| b[k] - a[k]), std::array::from_fn(|k| c[k] - a[k]));
            let face = [v[1] * u[2] - v[2] * u[1], v[2] * u[0] - v[0] * u[2], v[0] * u[1] - v[1] * u[0]];
            for &i in t {
                (0..3).for_each(|k| normals[i as usize][k] += face[k]);
            }
        }
        for n in &mut normals {
            let length = n.iter().map(|v| v * v).sum::<f32>().sqrt();
            *n = if length > 0.0 { n.map(|v| v / length) } else { [0.0, 1.0, 0.0] };
        }
        MeshData {
            name: name.to_string(),
            materials: vec![MaterialSlot { slot_name: name.to_string(), material }],
            sections: vec![Section { material_index: 0, first_index: 0, index_count: indices.len() as u32 }],
            positions: positions.into_iter().flatten().collect(),
            normals: normals.into_iter().flatten().collect(),
            uvs: self.grid.iter().flat_map(|&(x, y, _)| [x / TEXTURE_REPEAT_QUADS, y / TEXTURE_REPEAT_QUADS]).collect(),
            indices,
            ..MeshData::default()
        }
    }
}

fn read_field(pkg: &Package, export: &ObjectExport) -> Option<(HeightField, (i32, i32), i32)> {
    let data = pkg.export_data(export).ok()?;
    let mut r = Reader::new(data);
    let props = read_object_header(pkg, export, &mut r).ok()?;
    let field = HeightField::find(&data[r.pos..])?;
    let spacing = match props.get("CollisionScale") {
        Some(PropValue::Float(v)) if *v >= 1.0 => v.round() as i32,
        _ => 1,
    };
    Some((field, (int(&props, "SectionBaseX"), int(&props, "SectionBaseY")), spacing))
}

pub fn landscape_roots(pkg: &Package) -> Vec<i32> {
    let actors = pkg.exports.iter().filter(|e| pkg.export_class_name(e).is_some_and(is_landscape));
    actors.filter_map(|e| Some(prop_object(&read_props(pkg, e)?, "RootComponent"))).filter(|root| *root > 0).collect()
}

pub fn read_landscapes(pkg: &Package, world: impl Fn(i32) -> Transform) -> Vec<MeshData> {
    let mut grounds: BTreeMap<i32, Ground> = BTreeMap::new();
    for export in &pkg.exports {
        if pkg.export_class_name(export) != Some("LandscapeHeightfieldCollisionComponent") {
            continue;
        }
        if let Some((field, base, spacing)) = read_field(pkg, export) {
            grounds.entry(export.outer_index).or_default().add(&field, base, spacing);
        }
    }
    grounds
        .into_iter()
        .filter_map(|(owner, ground)| {
            let actor = export_at(pkg, owner).filter(|e| pkg.export_class_name(e).is_some_and(is_landscape))?;
            let props = read_props(pkg, actor)?;
            if prop_bool(&props, "bHidden") || ground.indices.is_empty() {
                return None;
            }
            let material = pkg.import_path(prop_object(&props, "LandscapeMaterial"));
            Some(ground.into_mesh(&actor.object_name, material, &world(prop_object(&props, "RootComponent"))))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(heights: [i16; 9], hole: Option<usize>) -> Vec<u8> {
        let mut out = vec![9, 9];
        out.extend(HEIGHT_FIELD_TAG);
        out.extend([1u32, 3, 3].iter().flat_map(|v| v.to_le_bytes()));
        out.resize(2 + SAMPLES_AT, 0);
        for (i, h) in heights.iter().enumerate() {
            out.extend(h.to_le_bytes());
            out.extend(if hole == Some(i) { [HOLE_MATERIAL | 0x80, HOLE_MATERIAL] } else { [0x80, 0] });
        }
        out
    }

    #[test]
    fn rows_run_against_x_and_columns_along_y() {
        let field = HeightField::find(&field([0, 10, 20, 100, 110, 120, 200, 210, 220], None)).unwrap();
        assert_eq!(field.heights[field.at(0, 0)], 200);
        assert_eq!(field.heights[field.at(2, 1)], 10);
        assert!(HeightField::find(&[0; 200]).is_none());
    }

    #[test]
    fn neighbours_share_their_edge_and_face_up() {
        let flat = HeightField::find(&field([128; 9], None)).unwrap();
        let mut ground = Ground::default();
        ground.add(&flat, (0, 0), 1);
        ground.add(&flat, (2, 0), 1);
        let place = Transform { scale: [100.0; 3], ..Transform::IDENTITY };
        let mesh = ground.into_mesh("Landscape", None, &place);
        assert_eq!((mesh.positions.len(), mesh.indices.len()), (15 * 3, 8 * 6));
        assert!(mesh.normals.chunks(3).all(|n| n[1] > 0.99), "{:?}", &mesh.normals[..3]);
        assert!(mesh.positions.chunks(3).all(|p| (p[1] - 1.0).abs() < 1e-4));
    }

    #[test]
    fn holes_are_left_open() {
        let mut ground = Ground::default();
        ground.add(&HeightField::find(&field([0; 9], Some(3))).unwrap(), (0, 0), 1);
        assert_eq!(ground.indices.len(), 3 * 6);
    }
}
