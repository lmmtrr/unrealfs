use crate::bulk::read_bulk_data;
use crate::package::{ObjectExport, Package};
use crate::properties::{prop_bool, read_object_header, PropValue};
use crate::reader::{Reader, Result};

const MAX_FORMATS: i32 = 16;
const MAX_CHUNKS: i32 = 1 << 16;
const CHUNK_COOKED: u32 = 1;
const CHUNK_HAS_SEEK_OFFSET: u32 = 2;
const CHUNK_FLAGS: u32 = 7;
const FORMATS: &[&str] = &["BINKA", "OGG", "OPUS", "ADPCM", "PCM", "RADA"];
const GUID_SIZE: usize = 16;
const MAX_PROPERTY_BYTES: usize = 4096;
const HEADER_PADDINGS: [usize; 2] = [0, 4];

pub struct Sound {
    pub format: String,
    pub data: Vec<u8>,
    pub duration: Option<f32>,
}

fn read_formats(pkg: &Package, r: &mut Reader) -> Result<(String, Vec<u8>)> {
    let count = r.i32()?;
    if !(1..=MAX_FORMATS).contains(&count) {
        return Err(format!("invalid sound format count {}", count));
    }
    let mut best: Option<(String, Vec<u8>)> = None;
    for _ in 0..count {
        let name = pkg.read_name(r)?;
        let data = copy_bulk(pkg, r)?;
        if !data.is_empty() && best.as_ref().is_none_or(|(n, _)| !n.starts_with("OGG") && name.starts_with("OGG")) {
            best = Some((name, data));
        }
    }
    best.ok_or_else(|| "sound has no audio data".to_string())
}

fn copy_bulk(pkg: &Package, r: &mut Reader) -> Result<Vec<u8>> {
    let mut inner = Reader::new(r.data);
    inner.pos = r.pos;
    let data = read_bulk_data(pkg, &mut inner)?.map(<[u8]>::to_vec).unwrap_or_default();
    r.pos = inner.pos;
    Ok(data)
}

fn read_chunks(pkg: &Package, r: &mut Reader) -> Result<(String, Vec<u8>)> {
    r.skip(GUID_SIZE)?;
    let count = r.i32()?;
    if !(1..=MAX_CHUNKS).contains(&count) {
        return Err(format!("invalid sound chunk count {}", count));
    }
    let format = pkg.read_name(r)?;
    let mut out = Vec::new();
    for i in 0..count {
        let flags = r.u32()?;
        if flags & CHUNK_COOKED == 0 || flags & !CHUNK_FLAGS != 0 {
            return Err(format!("invalid sound chunk flags {} in chunk {}", flags, i));
        }
        let data = copy_bulk(pkg, r)?;
        r.i32()?;
        let used = r.i32()?;
        if flags & CHUNK_HAS_SEEK_OFFSET != 0 {
            r.u32()?;
        }
        let used = usize::try_from(used).ok().and_then(|n| data.get(..n)).ok_or_else(|| format!("sound chunk {} is truncated ({} of {})", i, data.len(), used))?;
        out.extend_from_slice(used);
    }
    if out.is_empty() { Err("sound has no audio data".to_string()) } else { Ok((format, out)) }
}

fn read_body(pkg: &Package, data: &[u8], start: usize, streamed: bool) -> Result<(String, Vec<u8>)> {
    let mut first_error = None;
    for chunked in [streamed, !streamed] {
        for padding in HEADER_PADDINGS {
            let mut r = Reader::new(data);
            r.pos = start + padding;
            match if chunked { read_chunks(pkg, &mut r) } else { read_formats(pkg, &mut r) } {
                Ok(found) => return Ok(found),
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
    }
    Err(first_error.unwrap_or_default())
}

fn find_body(pkg: &Package, data: &[u8]) -> Result<(String, Vec<u8>)> {
    let read_at = |pos: usize| {
        let mut r = Reader::new(data);
        r.pos = pos;
        r
    };
    let starts: Vec<usize> = (0..data.len().min(MAX_PROPERTY_BYTES))
        .filter(|&at| {
            let mut r = read_at(at);
            r.i32().is_ok_and(|count| (1..=MAX_CHUNKS).contains(&count)) && pkg.read_name(&mut r).is_ok_and(|name| FORMATS.iter().any(|f| name.starts_with(f)))
        })
        .collect();
    let chunked = starts.iter().filter_map(|at| at.checked_sub(GUID_SIZE)).find_map(|at| read_chunks(pkg, &mut read_at(at)).ok());
    chunked.or_else(|| starts.iter().rev().find_map(|&at| read_formats(pkg, &mut read_at(at)).ok())).ok_or_else(|| match pkg.ubulk {
        Some(_) => "could not find the sound data".to_string(),
        None => format!("{} needs its .ubulk file", pkg.path),
    })
}

pub fn read_sound(pkg: &Package, export: &ObjectExport) -> Result<Sound> {
    let data = pkg.export_data(export)?;
    if pkg.lacks_mappings() {
        let (format, data) = find_body(pkg, data)?;
        return Ok(Sound { format, data, duration: None });
    }
    let mut r = Reader::new(data);
    let props = read_object_header(pkg, export, &mut r)?;
    if !r.bool32()? {
        return Err("uncooked (editor) sounds are not supported".into());
    }
    let (format, audio) = read_body(pkg, data, r.pos, prop_bool(&props, "bStreaming"))?;
    let duration = match props.get("Duration") {
        Some(PropValue::Float(v)) => Some(*v),
        _ => None,
    };
    Ok(Sound { format, data: audio, duration })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(ubulk: &[u8]) -> Package {
        Package {
            path: "sound".into(),
            names: vec!["OGG".into(), "OPUS".into()],
            imports: Vec::new(),
            exports: Vec::new(),
            header_size: 0,
            bulk_data_start_offset: 0,
            engine_version: None,
            is_ue5: false,
            ue5_version: 0,
            unversioned_properties: false,
            soft_object_path_list: false,
            soft_object_paths: Vec::new(),
            mappings: None,
            data_resources: None,
            uexp: Vec::new(),
            ubulk: Some(ubulk.to_vec()),
            uptnl: None,
        }
    }

    fn put(out: &mut Vec<u8>, values: &[i32]) {
        values.iter().for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
    }

    fn chunked() -> Vec<u8> {
        let mut d = vec![7; 16];
        put(&mut d, &[2, 0, 0, 1, 0x48, 4, 4, 0, 0]);
        d.extend_from_slice(b"ab__");
        put(&mut d, &[4, 2, 3, 0x101, 4, 4, 2, 0, 4, 3, 99]);
        d
    }

    #[test]
    fn streamed_chunks_are_joined_without_their_padding() {
        let pkg = package(b"--cde_");
        assert_eq!(read_body(&pkg, &chunked(), 0, true), Ok(("OGG".into(), b"abcde".to_vec())));
        assert_eq!(read_body(&pkg, &chunked(), 0, false), Ok(("OGG".into(), b"abcde".to_vec())));
    }

    #[test]
    fn ogg_is_preferred_among_inline_formats() {
        let mut d = Vec::new();
        put(&mut d, &[2, 1, 0, 0x48, 2, 2, 0, 0]);
        d.extend_from_slice(b"op");
        put(&mut d, &[0, 0, 0x48, 2, 2, 0, 0]);
        d.extend_from_slice(b"og");
        assert_eq!(read_body(&package(b""), &d, 0, false), Ok(("OGG".into(), b"og".to_vec())));
    }

    #[test]
    fn sound_is_found_behind_unknown_properties() {
        let mut d = vec![2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9];
        d.extend_from_slice(&chunked());
        assert_eq!(find_body(&package(b"--cde_"), &d), Ok(("OGG".into(), b"abcde".to_vec())));
        let mut pkg = package(b"");
        pkg.ubulk = None;
        assert!(find_body(&pkg, &d).unwrap_err().contains(".ubulk"));
    }

    #[test]
    fn a_missing_ubulk_is_reported() {
        let mut pkg = package(b"");
        pkg.ubulk = None;
        assert!(read_body(&pkg, &chunked(), 0, true).unwrap_err().contains(".ubulk"));
    }
}
