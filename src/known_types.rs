use crate::package::{ObjectExport, Package};
use crate::properties::{PropValue, Properties};
use crate::reader::{Reader, Result};
use crate::texture::is_texture_class;
use crate::unversioned::{present_properties, read_value};
use crate::usmap::{Mappings, PropSchema, PropType, StructSchema};
use std::sync::OnceLock;

const PARAMETER_ARRAYS: [(usize, &str, &str); 4] = [
    (0, "ScalarParameterValues", "ScalarParameterValue"),
    (1, "VectorParameterValues", "VectorParameterValue"),
    (2, "DoubleVectorParameterValues", "DoubleVectorParameterValue"),
    (3, "TextureParameterValues", "TextureParameterValue"),
];
const BLEND_MODES: [&str; 8] = [
    "BLEND_Opaque",
    "BLEND_Masked",
    "BLEND_Translucent",
    "BLEND_Additive",
    "BLEND_Modulate",
    "BLEND_AlphaComposite",
    "BLEND_AlphaHoldout",
    "BLEND_TranslucentColoredTransmittance",
];
const SHADING_MODELS: [&str; 13] = [
    "MSM_Unlit",
    "MSM_DefaultLit",
    "MSM_Subsurface",
    "MSM_PreintegratedSkin",
    "MSM_ClearCoat",
    "MSM_SubsurfaceProfile",
    "MSM_TwoSidedFoliage",
    "MSM_Hair",
    "MSM_Cloth",
    "MSM_Eye",
    "MSM_SingleLayerWater",
    "MSM_ThinTranslucent",
    "MSM_Strata",
];
const DEFAULT_SHADING_MODEL: usize = 1;
const MIN_CLIP_INDEX: usize = 10;
const MIN_CLIP_VALUE: f32 = 1e-6;
const TWO_SIDED_LAYOUT: (usize, usize) = (24, 14);
const MAX_PARAMETER: f32 = 1e12;
const MAX_SECONDS: f32 = 1e6;
const SEQUENCE_SETTINGS: [&str; 3] = ["AnimBoneCompressionSettings", "AnimCurveCompressionSettings", "VariableFrameStrippingSettings"];
const ADDITIVE_TYPES: [&str; 3] = ["AAT_None", "AAT_LocalSpaceBase", "AAT_RotationOffsetMeshSpace"];
const MAX_UNKNOWN_ITEMS: usize = 6;
const MAX_UNKNOWN_BYTES: usize = 32;

type Items<'a> = &'a [(usize, bool)];

fn schema(props: Vec<(&str, PropType)>) -> StructSchema {
    let props: Vec<PropSchema> = props
        .into_iter()
        .enumerate()
        .map(|(i, (name, ty))| PropSchema { name: name.to_string(), schema_index: i as u16, array_size: 1, ty })
        .collect();
    StructSchema { super_name: None, prop_count: props.len() as u16, props }
}

pub(crate) fn mappings() -> &'static Mappings {
    static KNOWN: OnceLock<Mappings> = OnceLock::new();
    KNOWN.get_or_init(|| {
        let of = |name: &str| PropType::Struct(name.to_string());
        let mut known = Mappings::default();
        let mut add = |name: &str, props| known.structs.insert(name.to_string(), schema(props));
        add(
            "SCS_Node",
            vec![
                ("ComponentClass", PropType::Object),
                ("ComponentTemplate", PropType::Object),
                ("CookedComponentInstancingData", PropType::Unknown),
                ("AttachToName", PropType::Name),
                ("ParentComponentOrVariableName", PropType::Name),
                ("ParentComponentOwnerClassName", PropType::Name),
                ("bIsParentComponentNative", PropType::Bool),
                ("ChildNodes", PropType::Array(Box::new(PropType::Object))),
                ("MetaDataArray", PropType::Unknown),
                ("VariableGuid", of("Guid")),
                ("InternalVariableName", PropType::Name),
            ],
        );
        add(
            "SkeletalMeshSocket",
            vec![
                ("SocketName", PropType::Name),
                ("BoneName", PropType::Name),
                ("RelativeLocation", of("Vector")),
                ("RelativeRotation", of("Rotator")),
                ("RelativeScale", of("Vector")),
                ("bForceAlwaysAnimated", PropType::Bool),
            ],
        );
        add(
            "AnimSegment",
            vec![
                ("AnimReference", PropType::Object),
                ("StartPos", PropType::Float),
                ("AnimStartTime", PropType::Float),
                ("AnimEndTime", PropType::Float),
                ("AnimPlayRate", PropType::Float),
                ("LoopingCount", PropType::Int),
            ],
        );
        add("AnimTrack", vec![("AnimSegments", PropType::Array(Box::new(of("AnimSegment"))))]);
        add("SlotAnimationTrack", vec![("SlotName", PropType::Name), ("AnimTrack", of("AnimTrack"))]);
        add("MaterialParameterInfo", vec![("Name", PropType::Name), ("Association", PropType::Byte), ("Index", PropType::Int)]);
        let values = [PropType::Float, of("LinearColor"), of("Vector4"), PropType::Object];
        for ((_, _, name), value) in PARAMETER_ARRAYS.into_iter().zip(values) {
            add(name, vec![("ParameterInfo", of("MaterialParameterInfo")), ("ParameterValue", value), ("ExpressionGUID", of("Guid"))]);
        }
        known
    })
}

fn import_class(pkg: &Package, index: i32) -> Option<&str> {
    let at = usize::try_from(index.checked_neg()?).ok()?.checked_sub(1)?;
    pkg.imports.get(at).map(|i| i.class_name.as_str())
}

pub(crate) fn referenced_mesh(pkg: &Package, export: &ObjectExport) -> Option<String> {
    let data = pkg.export_data(export).ok()?;
    let mut found = data
        .windows(4)
        .map(|w| i32::from_le_bytes(w.try_into().unwrap()))
        .filter(|&i| matches!(import_class(pkg, i), Some("SkeletalMesh" | "StaticMesh")));
    let first = found.next()?;
    if found.any(|i| i != first) { None } else { pkg.import_path(first) }
}

fn is_segment(pkg: &Package, segment: &PropValue) -> bool {
    let PropValue::Struct(segment) = segment else { return false };
    let time = |key: &str| match segment.get(key) {
        Some(PropValue::Float(v)) => v.is_finite() && v.abs() < MAX_SECONDS,
        _ => true,
    };
    matches!(segment.get("AnimReference"), Some(PropValue::Object(i)) if import_class(pkg, *i).is_some_and(|c| c.starts_with("Anim")))
        && ["StartPos", "AnimStartTime", "AnimEndTime", "AnimPlayRate"].into_iter().all(time)
}

fn is_slot(pkg: &Package, slot: &PropValue) -> bool {
    let PropValue::Struct(slot) = slot else { return false };
    let Some(PropValue::Struct(track)) = slot.get("AnimTrack") else { return false };
    matches!(track.get("AnimSegments"), Some(PropValue::Array(segments)) if segments.iter().all(|s| is_segment(pkg, s)))
}

pub(crate) fn read_montage_properties(pkg: &Package, export: &ObjectExport) -> Option<Properties> {
    let data = pkg.export_data(export).ok()?;
    let ty = PropType::Array(Box::new(PropType::Struct("SlotAnimationTrack".to_string())));
    let has_segments = |slot: &PropValue| matches!(slot, PropValue::Struct(s) if matches!(s.get("AnimTrack"), Some(PropValue::Struct(t)) if matches!(t.get("AnimSegments"), Some(PropValue::Array(a)) if !a.is_empty())));
    let slots = (0..data.len()).find_map(|start| {
        let mut r = Reader::new(data);
        r.pos = start;
        match read_value(pkg, mappings(), &mut r, &ty).ok()? {
            PropValue::Array(slots) if slots.iter().all(|s| is_slot(pkg, s)) && slots.iter().any(has_segments) => Some(slots),
            _ => None,
        }
    })?;
    let mut props = Properties::from([("SlotAnimTracks".to_string(), PropValue::Array(slots))]);
    if let Some(at) = pkg.imports.iter().position(|i| i.class_name == "Skeleton") {
        props.insert("Skeleton".to_string(), PropValue::Object(-(at as i32) - 1));
    }
    Some(props)
}

pub(crate) fn read_sequence_properties(pkg: &Package, export: &ObjectExport) -> Properties {
    let mut props = Properties::new();
    if let Some(at) = pkg.imports.iter().position(|i| i.class_name == "Skeleton") {
        props.insert("Skeleton".to_string(), PropValue::Object(-(at as i32) - 1));
    }
    let additive = || -> Result<u8> {
        let mut r = Reader::new(pkg.export_data(export)?);
        for (index, zero) in present_properties(&mut r)? {
            let class = SEQUENCE_SETTINGS.get(index);
            match class {
                None => return if index == SEQUENCE_SETTINGS.len() && !zero { r.u8() } else { Ok(0) },
                Some(_) if zero => {}
                Some(class) => {
                    if import_class(pkg, r.i32()?) != Some(*class) {
                        return Ok(0);
                    }
                }
            }
        }
        Ok(0)
    };
    if let Some(name) = additive().ok().and_then(|v| ADDITIVE_TYPES.get(usize::from(v))) {
        props.insert("AdditiveAnimType".to_string(), PropValue::Name(name.to_string()));
    }
    props
}

fn is_parameter(pkg: &Package, entry: &PropValue) -> bool {
    let PropValue::Struct(entry) = entry else { return false };
    let Some(PropValue::Struct(info)) = entry.get("ParameterInfo") else { return false };
    if !matches!(info.get("Name"), Some(PropValue::Name(n)) if !n.is_empty()) {
        return false;
    }
    let real = |v: &f32| v.is_finite() && v.abs() < MAX_PARAMETER;
    match entry.get("ParameterValue") {
        Some(PropValue::Float(v)) => real(v),
        Some(PropValue::Color(v)) => v.iter().all(real),
        Some(PropValue::Object(i)) => *i == 0 || import_class(pkg, *i).is_some_and(is_texture_class),
        None => true,
        _ => false,
    }
}

fn read_parameters(pkg: &Package, r: &mut Reader, name: &str) -> Result<PropValue> {
    let ty = PropType::Array(Box::new(PropType::Struct(name.to_string())));
    match read_value(pkg, mappings(), r, &ty)? {
        PropValue::Array(items) if !items.is_empty() && items.iter().all(|e| is_parameter(pkg, e)) => Ok(PropValue::Array(items)),
        _ => Err(format!("not an array of {}", name)),
    }
}

fn read_overrides(r: &mut Reader) -> Result<Properties> {
    let items = present_properties(r)?;
    let mut bytes = Vec::new();
    let mut clip = None;
    for &(index, zero) in &items {
        let start = r.pos;
        if index >= MIN_CLIP_INDEX && !zero {
            let value = r.f32().unwrap_or_default();
            if (MIN_CLIP_VALUE..=1.0).contains(&value) {
                clip = Some((index, value));
                break;
            }
            r.pos = start;
        }
        bytes.push((index, if zero { 0 } else { r.u8()? as usize }));
    }
    let (at, value) = clip.ok_or("no opacity mask clip value")?;
    let byte = |index: usize| bytes.iter().find(|b| b.0 == index).map(|b| b.1);
    if bytes.iter().any(|&(i, v)| i + 2 < at && v > 1) {
        return Err("unexpected material overrides".into());
    }
    let mut out = Properties::new();
    let mut put = |key: &str, value: PropValue| {
        out.insert(format!("bOverride_{}", key), PropValue::Bool(true));
        out.insert(key.to_string(), value);
    };
    let blend = byte(at - 2).unwrap_or(0);
    put("BlendMode", PropValue::Name(BLEND_MODES.get(blend).ok_or("unknown blend mode")?.to_string()));
    if let Some(model) = SHADING_MODELS.get(byte(at - 1).unwrap_or(DEFAULT_SHADING_MODEL)) {
        put("ShadingModel", PropValue::Name(model.to_string()));
    }
    put("OpacityMaskClipValue", PropValue::Float(value));
    if at == TWO_SIDED_LAYOUT.0 {
        put("TwoSided", PropValue::Bool(byte(TWO_SIDED_LAYOUT.1) == Some(1)));
    }
    Ok(out)
}

fn read_parameter_block(pkg: &Package, r: &mut Reader, items: Items, base: usize) -> Result<Properties> {
    let mut out = Properties::new();
    for &(index, zero) in items {
        let known = index.checked_sub(base).and_then(|offset| PARAMETER_ARRAYS.iter().find(|a| a.0 == offset));
        match known {
            Some(_) if zero => {}
            Some((_, key, name)) => {
                out.insert(key.to_string(), read_parameters(pkg, r, name)?);
            }
            None if zero => {}
            None => {
                out.insert("BasePropertyOverrides".to_string(), PropValue::Struct(read_overrides(r)?));
                break;
            }
        }
    }
    Ok(out)
}

fn read_after_parent(pkg: &Package, r: &mut Reader, items: Items) -> Option<Properties> {
    let start = r.pos;
    let places = || (0..items.len().min(MAX_UNKNOWN_ITEMS)).flat_map(|item| (item..=item * MAX_UNKNOWN_BYTES).map(move |skip| (item, start + skip)));
    for (item, at) in places() {
        for (offset, ..) in PARAMETER_ARRAYS {
            let Some(base) = items[item].0.checked_sub(offset).filter(|_| !items[item].1) else { continue };
            r.pos = at;
            if let Some(found) = read_parameter_block(pkg, r, &items[item..], base).ok().filter(|p| p.contains_key("BasePropertyOverrides")) {
                return Some(found);
            }
        }
    }
    for (_, at) in places().filter(|&(item, _)| !items[item].1) {
        r.pos = at;
        if let Ok(overrides) = read_overrides(r) {
            return Some(Properties::from([("BasePropertyOverrides".to_string(), PropValue::Struct(overrides))]));
        }
    }
    None
}

pub(crate) fn read_material_instance(pkg: &Package, export: &ObjectExport) -> Option<Properties> {
    let mut r = Reader::new(pkg.export_data(export).ok()?);
    let items = present_properties(&mut r).ok()?;
    for (i, &(_, zero)) in items.iter().enumerate() {
        if zero {
            continue;
        }
        let index = r.i32().ok()?;
        if import_class(pkg, index)?.starts_with("Material") {
            let mut props = read_after_parent(pkg, &mut r, &items[i + 1..]).unwrap_or_default();
            props.insert("Parent".to_string(), PropValue::Object(index));
            return Some(props);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::material::read_material;
    use crate::package::ObjectImport;
    use crate::texture::read_texture;

    const THREE_VALUES: [u8; 2] = [0x00, 0x07];

    fn package(class: &str, data: Vec<u8>) -> Package {
        let import = |class_name: &str, outer_index, object_name: &str| ObjectImport { class_name: class_name.into(), outer_index, object_name: object_name.into() };
        Package {
            path: "Asset".into(),
            names: ["None", "Tint", "BaseColor", "PF_B8G8R8A8", "Part", "Hand", "Body"].map(String::from).to_vec(),
            imports: vec![
                import("Class", 0, class),
                import("Package", 0, "/Game/Parent"),
                import("Material", -2, "Parent"),
                import("Package", 0, "/Game/Color"),
                import("Texture2D", -4, "Color"),
                import("SkeletalMesh", -4, "Mesh"),
                import("SkeletalMesh", -4, "Other"),
            ],
            exports: vec![export(-1, "Asset", 0, data.len())],
            header_size: 0,
            bulk_data_start_offset: 0,
            engine_version: None,
            is_ue5: true,
            ue5_version: 0,
            unversioned_properties: true,
            soft_object_path_list: false,
            soft_object_paths: Vec::new(),
            mappings: None,
            data_resources: None,
            uexp: data,
            ubulk: None,
            uptnl: None,
        }
    }

    fn export(class_index: i32, name: &str, offset: usize, size: usize) -> ObjectExport {
        ObjectExport { class_index, super_index: 0, template_index: 0, outer_index: 0, object_name: name.into(), serial_size: size as i64, serial_offset: offset as i64 }
    }

    fn header(indices: &[usize]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut next = 0;
        for (i, &index) in indices.iter().enumerate() {
            let last = if i + 1 == indices.len() { 0x100 } else { 0 };
            out.extend_from_slice(&((index - next) as u16 | 1 << 9 | last).to_le_bytes());
            next = index + 1;
        }
        out
    }

    fn parameter(name: i32, value: &[u8]) -> Vec<u8> {
        let mut out = 1i32.to_le_bytes().to_vec();
        out.extend(THREE_VALUES);
        out.extend(THREE_VALUES);
        out.extend(name.to_le_bytes());
        out.extend(0i32.to_le_bytes());
        out.push(2);
        out.extend((-1i32).to_le_bytes());
        out.extend(value);
        out.extend([7; 16]);
        out
    }

    fn overrides() -> Vec<u8> {
        let mut out = header(&[1, 14, 22, 23, 24]);
        out.extend([1, 1, 2, 0]);
        out.extend(0.25f32.to_le_bytes());
        out
    }

    fn check(indices: &[usize], unknown: &[u8]) {
        let mut data = header(indices);
        data.extend((-3i32).to_le_bytes());
        data.extend(unknown);
        data.extend(parameter(1, &0.5f32.to_le_bytes()));
        data.extend(parameter(2, &(-5i32).to_le_bytes()));
        data.extend(overrides());
        data.extend([0; 12]);
        let info = read_material(&package("MaterialInstanceConstant", data), |_| None).unwrap();
        assert_eq!(info.parents, ["Parent"]);
        assert_eq!((info.scalars[0].name.as_str(), info.scalars[0].value), ("Tint", 0.5));
        assert_eq!((info.textures[0].name.as_str(), info.textures[0].texture.as_str()), ("BaseColor", "/Game/Color"));
        assert_eq!(info.blend_mode.as_deref(), Some("BLEND_Translucent"));
        assert_eq!(info.shading_model.as_deref(), Some("MSM_Unlit"));
        assert_eq!((info.two_sided, info.opacity_mask_clip_value), (Some(true), Some(0.25)));
    }

    #[test]
    fn material_instance_is_read_without_mappings() {
        check(&[10, 18, 21, 27], &[]);
        check(&[9, 16, 19, 25], &[]);
        check(&[10, 12, 18, 21, 27], &[1]);
        check(&[10, 11, 18, 21, 27], &[1, 0, 0, 0, 0, 0, 0, 0, 0x80, 3, 1]);
    }

    #[test]
    fn texture_is_found_without_mappings() {
        let mut data = header(&[4, 9]);
        data.extend([9; 21]);
        data.extend([0; 4]);
        data.extend([5, 0, 5, 0]);
        for v in [1i32, 1, 3, 0, 0, 0] {
            data.extend(v.to_le_bytes());
        }
        data.extend([0; 16]);
        for v in [1i32, 1, 1, 12] {
            data.extend(v.to_le_bytes());
        }
        data.extend(b"PF_B8G8R8A8\0");
        for v in [0i32, 1, 0x40, 4, 4, 0, 0] {
            data.extend(v.to_le_bytes());
        }
        data.extend([30, 20, 10, 255]);
        for v in [1i32, 1, 1] {
            data.extend(v.to_le_bytes());
        }
        let texture = read_texture(&package("Texture2D", data)).unwrap();
        assert_eq!((texture.width, texture.height, texture.format.as_str()), (1, 1, "PF_B8G8R8A8"));
        assert_eq!(texture.rgba, [10, 20, 30, 255]);
    }

    #[test]
    fn component_mesh_is_the_only_referenced_mesh() {
        let mut data = vec![0x05, 0x03, 0x01];
        data.extend((-6i32).to_le_bytes());
        data.extend((-6i32).to_le_bytes());
        let pkg = package("CustomComponent", data.clone());
        assert_eq!(referenced_mesh(&pkg, &pkg.exports[0]).as_deref(), Some("/Game/Color.Mesh"));
        data.extend((-7i32).to_le_bytes());
        let pkg = package("CustomComponent", data);
        assert_eq!(referenced_mesh(&pkg, &pkg.exports[0]), None);
    }

    #[test]
    fn script_node_is_read_without_mappings() {
        let mut data = header(&[1, 3, 7, 10]);
        for v in [2i32, 5, 0, 1, 9, 4, 0, 0] {
            data.extend(v.to_le_bytes());
        }
        let pkg = package("SCS_Node", data);
        let props = crate::components::read_props(&pkg, &pkg.exports[0]).unwrap();
        assert!(matches!(props["ComponentTemplate"], PropValue::Object(2)));
        assert_eq!(crate::properties::prop_name(&props, "AttachToName").as_deref(), Some("Hand"));
        assert_eq!(crate::properties::prop_name(&props, "InternalVariableName").as_deref(), Some("Part"));
        assert!(matches!(&props["ChildNodes"], PropValue::Array(c) if matches!(c[..], [PropValue::Object(9)])));
    }

    fn put(out: &mut Vec<u8>, values: &[i32]) {
        values.iter().for_each(|v| out.extend(v.to_le_bytes()));
    }

    fn animation(additive: u8) -> Package {
        let mut data = header(&[0, 1, 2, 3, 24]);
        put(&mut data, &[-1, -2, -3]);
        data.push(additive);
        put(&mut data, &[-4, 0]);
        let mut pkg = package("AnimSequence", data);
        let classes = [SEQUENCE_SETTINGS[0], SEQUENCE_SETTINGS[1], SEQUENCE_SETTINGS[2], "Skeleton", "Class"];
        pkg.imports = classes.iter().map(|c| ObjectImport { class_name: c.to_string(), outer_index: 0, object_name: "AnimSequence".into() }).collect();
        pkg.exports[0].class_index = -5;
        pkg
    }

    #[test]
    fn additive_type_and_skeleton_are_read_without_mappings() {
        for (value, name) in [(1, "AAT_LocalSpaceBase"), (2, "AAT_RotationOffsetMeshSpace")] {
            let pkg = animation(value);
            let props = read_sequence_properties(&pkg, &pkg.exports[0]);
            assert_eq!(crate::properties::prop_name(&props, "AdditiveAnimType").as_deref(), Some(name));
            assert_eq!(crate::properties::prop_object(&props, "Skeleton"), -4);
        }
    }

    #[test]
    fn montage_segments_are_found_without_mappings() {
        let mut data = header(&[4, 9]);
        data.extend([9; 13]);
        put(&mut data, &[1]);
        data.extend(header(&[0, 1]));
        put(&mut data, &[4, 0]);
        data.extend(header(&[0]));
        put(&mut data, &[1]);
        data.extend(header(&[0, 3, 4, 5]));
        put(&mut data, &[-5]);
        data.extend(1.5f32.to_le_bytes());
        data.extend(2f32.to_le_bytes());
        put(&mut data, &[3, 0, 0]);
        let mut pkg = package("AnimMontage", data);
        pkg.imports[4].class_name = "AnimSequence".into();
        let montage = crate::montage::read_montage(&pkg).unwrap();
        assert_eq!((montage.slots.len(), montage.slots[0].name.as_str()), (1, "Part"));
        let segment = &montage.slots[0].segments[0];
        assert_eq!((segment.animation.as_str(), segment.end, segment.rate, segment.loops), ("/Game/Color", 1.5, 2.0, 3));
    }

    #[test]
    fn skeleton_and_socket_are_read_without_mappings() {
        let mut data = header(&[2, 5]);
        data.extend([0x80, 3, 1, 0x80, 3, 1]);
        put(&mut data, &[2, 6, 0, -1, 5, 0, 0, 2]);
        for x in [0f64, 3.0] {
            for v in [0.0, 0.0, 0.0, 1.0, x, 0.0, 0.0, 1.0, 1.0, 1.0] {
                data.extend(v.to_le_bytes());
            }
        }
        put(&mut data, &[2, 6, 0, 0, 5, 0, 1]);
        let bones = crate::animation::read_skeleton_bones(&package("Skeleton", data)).unwrap();
        assert_eq!(bones, ["Body", "Hand"]);
        let mut data = header(&[0, 1, 2]);
        put(&mut data, &[4, 0, 5, 0]);
        for v in [100f64, 0.0, 0.0] {
            data.extend(v.to_le_bytes());
        }
        put(&mut data, &[0]);
        let sockets = crate::skeletal_mesh::read_sockets(&package("SkeletalMeshSocket", data));
        assert_eq!((sockets[0].name.as_str(), sockets[0].bone.as_str()), ("Part", "Hand"));
        assert!(sockets[0].translation.iter().any(|v| (v.abs() - 1.0).abs() < 1e-5));
    }
}
