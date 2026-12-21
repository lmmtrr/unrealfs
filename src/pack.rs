use crate::lazy::{FileData, VirtualFiles, normalize};
use crate::pak::PakFile;
use crate::reader::Result;
use crate::zen::{IoEntry, IoStoreSet};
use memmap2::Mmap;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const PROGRESS_STEP: usize = 4096;

#[derive(Clone, Copy)]
enum Place {
    Pak(u32, u32),
    Io(u32, u32),
}

struct Part {
    ext: &'static str,
    place: Place,
}

pub struct PackedFile {
    pub path: String,
    pub size: u64,
}

#[derive(Default)]
pub struct PackListing {
    pub packages: Vec<PackedFile>,
    pub files: Vec<PackedFile>,
}

#[derive(Default)]
pub struct PackTree {
    paks: Vec<PakFile<Mmap>>,
    set: Option<IoStoreSet>,
    packages: HashMap<String, Vec<Part>>,
    files: HashMap<String, Place>,
}

fn is_header(ext: &str) -> bool {
    ext == "uasset" || ext == "umap"
}

impl PackTree {
    pub fn new(paks: Vec<PakFile<Mmap>>, set: Option<IoStoreSet>, progress: &dyn Fn(usize, usize)) -> (PackTree, PackListing) {
        let mut tree = PackTree { paks, set, ..PackTree::default() };
        let mut items: Vec<(String, u64, Place)> = Vec::new();
        for (i, pak) in tree.paks.iter().enumerate() {
            for (j, entry) in pak.entries.iter().enumerate() {
                if let Some(path) = pak.relative_path(entry) {
                    items.push((path.to_string_lossy().replace('\\', "/"), entry.size(), Place::Pak(i as u32, j as u32)));
                }
            }
        }
        if let Some(set) = &tree.set {
            for (i, store) in set.stores.iter().enumerate() {
                items.extend(set.entries(i).into_iter().map(|e| (e.path.to_string_lossy().replace('\\', "/"), store.chunk_size(e.chunk) as u64, Place::Io(i as u32, e.chunk as u32))));
            }
        }
        let mut headers: HashMap<String, (Place, PackedFile)> = HashMap::new();
        let mut files: HashMap<String, PackedFile> = HashMap::new();
        let total = items.len();
        for (i, (path, size, place)) in items.into_iter().enumerate() {
            if i % PROGRESS_STEP == 0 {
                progress(i, total);
            }
            let Some((stem, ext)) = crate::split_package_path(&path) else {
                let key = normalize(&path);
                tree.files.insert(key.clone(), place);
                files.insert(key, PackedFile { path, size });
                continue;
            };
            let key = normalize(&stem);
            let parts = tree.packages.entry(key.clone()).or_default();
            parts.retain(|p| p.ext != ext);
            parts.push(Part { ext, place });
            if is_header(ext) {
                headers.insert(key, (place, PackedFile { path, size }));
            }
        }
        let mut packages: Vec<(Place, PackedFile)> = headers.into_values().collect();
        packages.sort_unstable_by_key(|(place, _)| tree.disk_order(*place));
        let mut files: Vec<PackedFile> = files.into_values().collect();
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        let listing = PackListing { packages: packages.into_iter().map(|(_, file)| file).collect(), files };
        (tree, listing)
    }

    fn disk_order(&self, place: Place) -> (bool, u32, u64) {
        match place {
            Place::Pak(pak, entry) => (false, pak, entry as u64),
            Place::Io(store, chunk) => (true, store, self.set.as_ref().map_or(0, |set| set.stores[store as usize].chunk_offset(chunk as usize))),
        }
    }

    fn read_place(&self, place: Place, path: PathBuf) -> Result<FileData> {
        match place {
            Place::Pak(pak, entry) => {
                let pak = &self.paks[pak as usize];
                Ok(vec![(path, pak.read(&pak.entries[entry as usize])?)])
            }
            Place::Io(store, chunk) => {
                let set = self.set.as_ref().ok_or("invalid IoStore container")?;
                set.extract(&IoEntry { store: store as usize, path, chunk: chunk as usize })
            }
        }
    }
}

impl VirtualFiles for PackTree {
    fn read_header(&self, key: &str) -> Result<Vec<u8>> {
        let missing = || format!("{} is not in the containers", key);
        let (stem, ext) = crate::split_package_path(key).ok_or_else(missing)?;
        let part = self.packages.get(&normalize(&stem)).and_then(|parts| parts.iter().find(|p| p.ext == ext)).ok_or_else(missing)?;
        if let (Place::Io(store, chunk), Some(set)) = (part.place, &self.set)
            && let Some((_, header)) = set.scan_header(&IoEntry { store: store as usize, path: PathBuf::from(key), chunk: chunk as usize })
        {
            return Ok(header);
        }
        let files = self.read_place(part.place, PathBuf::from(key))?;
        files.into_iter().find(|(p, _)| p.extension().is_some_and(|e| is_header(&e.to_string_lossy().to_ascii_lowercase()))).map(|(_, bytes)| bytes).ok_or_else(missing)
    }

    fn read(&self, key: &str, path: &Path) -> Option<Result<FileData>> {
        if let Some(parts) = crate::split_package_path(key).and_then(|(stem, _)| self.packages.get(&stem)) {
            let mut out = Vec::new();
            for part in parts {
                match self.read_place(part.place, path.with_extension(part.ext)) {
                    Ok(files) => out.extend(files),
                    Err(e) => return Some(Err(e)),
                }
            }
            return Some(Ok(out));
        }
        self.files.get(key).map(|&place| self.read_place(place, path.to_path_buf()))
    }
}
