//! In-memory file system for the browser build (wasm32 has no OS files), with the subset of the
//! `std::fs` API the app uses, so call sites only change `std::fs` to `paths::fs`.
//! One thread-local map; `snapshot`/`restore` let the web build keep it in IndexedDB.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Default)]
struct Fs {
    files: BTreeMap<PathBuf, Vec<u8>>,
    dirs: BTreeSet<PathBuf>,
}

thread_local! {
    static FS: RefCell<Fs> = RefCell::new(Fs::default());
    static GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn bump() {
    GEN.with(|g| g.set(g.get() + 1));
}

/// Changes on every write/remove; lets the persistence task skip idle ticks.
pub fn generation() -> u64 {
    GEN.with(|g| g.get())
}

/// Files that survive a reload: everything except engine data (re-fetched), scratch, downloads,
/// uploads and slice caches.
fn persistent(p: &Path) -> bool {
    !["/web-engine", "/tmp", "/download", "/upload"].iter().any(|x| p.starts_with(x))
        && !p.components().any(|c| c.as_os_str() == ".cache")
        && !engine_state(p)
}

/// Engine selection and installs belong to the server (`/api/engine`), never to a browser or an account:
/// neither saved nor restored, so an old state cannot bring back an engine this server does not have.
fn engine_state(p: &Path) -> bool {
    p.file_name().is_some_and(|n| n == "engines.json") || p.components().any(|c| c.as_os_str() == "engines")
}

fn encode(keep: impl Fn(&Path, &[u8]) -> bool) -> Vec<u8> {
    FS.with(|fs| {
        let mut out = Vec::new();
        for (p, bytes) in fs.borrow().files.iter().filter(|(p, b)| persistent(p) && keep(p, b)) {
            let name = p.to_string_lossy();
            out.extend((name.len() as u32).to_le_bytes());
            out.extend(name.as_bytes());
            out.extend((bytes.len() as u64).to_le_bytes());
            out.extend(bytes);
        }
        out
    })
}

/// Serialises the persistent files: repeated (u32 path len, path, u64 len, bytes).
pub fn snapshot() -> Vec<u8> {
    encode(|_, _| true)
}

/// Max size of one synced file and of the whole synced blob (the server accepts 5 MB).
const SYNC_FILE_MAX: usize = 1 << 20;
const SYNC_TOTAL_MAX: usize = 4 << 20;

/// The part of [`snapshot`] that follows the user's account (settings and presets): small files only
/// (models, caches and anything big stay in this browser). Empty when over the total cap.
pub fn snapshot_sync() -> Vec<u8> {
    let out = encode(|_, b| b.len() <= SYNC_FILE_MAX);
    if out.len() > SYNC_TOTAL_MAX { Vec::new() } else { out }
}

pub fn restore(mut data: &[u8]) {
    while data.len() >= 4 {
        let n = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
        if data.len() < 4 + n + 8 {
            return;
        }
        let name = String::from_utf8_lossy(&data[4..4 + n]).into_owned();
        let len = u64::from_le_bytes(data[4 + n..12 + n].try_into().unwrap()) as usize;
        if data.len() < 12 + n + len {
            return;
        }
        if persistent(Path::new(&name)) {
            put(name, data[12 + n..12 + n + len].to_vec());
        }
        data = &data[12 + n + len..];
    }
}

fn norm(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        use std::path::Component::*;
        match c {
            CurDir => {}
            ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn not_found(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("{}: no such file or directory (in-memory)", path.display()))
}

fn with<R>(f: impl FnOnce(&mut Fs) -> R) -> R {
    FS.with(|fs| f(&mut fs.borrow_mut()))
}

fn is_dir_in(fs: &Fs, p: &Path) -> bool {
    p == Path::new("/") || p == Path::new("") || fs.dirs.contains(p) || fs.files.keys().any(|k| k.starts_with(p) && k != p)
}

pub fn put(path: impl AsRef<Path>, bytes: Vec<u8>) {
    bump();
    let p = norm(path.as_ref());
    with(|fs| {
        for a in p.ancestors().skip(1) {
            fs.dirs.insert(a.to_path_buf());
        }
        fs.files.insert(p, bytes);
    });
}

pub fn get(path: impl AsRef<Path>) -> Option<Vec<u8>> {
    let p = norm(path.as_ref());
    with(|fs| fs.files.get(&p).cloned())
}

pub fn exists(path: impl AsRef<Path>) -> bool {
    let p = norm(path.as_ref());
    with(|fs| fs.files.contains_key(&p) || is_dir_in(fs, &p))
}
pub fn is_file(path: impl AsRef<Path>) -> bool {
    let p = norm(path.as_ref());
    with(|fs| fs.files.contains_key(&p))
}
pub fn is_dir(path: impl AsRef<Path>) -> bool {
    let p = norm(path.as_ref());
    with(|fs| is_dir_in(fs, &p))
}

pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    get(path.as_ref()).ok_or_else(|| not_found(path.as_ref()))
}
pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    String::from_utf8(read(path)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
pub fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    put(path, contents.as_ref().to_vec());
    Ok(())
}
pub fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    let p = norm(path.as_ref());
    with(|fs| {
        for a in p.ancestors() {
            fs.dirs.insert(a.to_path_buf());
        }
    });
    Ok(())
}
pub fn create_dir(path: impl AsRef<Path>) -> io::Result<()> {
    create_dir_all(path)
}
pub fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
    bump();
    let p = norm(path.as_ref());
    with(|fs| fs.files.remove(&p).map(|_| ()).ok_or_else(|| not_found(&p)))
}
pub fn remove_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    bump();
    let p = norm(path.as_ref());
    with(|fs| {
        fs.files.retain(|k, _| !k.starts_with(&p));
        fs.dirs.retain(|k| !k.starts_with(&p));
    });
    Ok(())
}
pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let (f, t) = (norm(from.as_ref()), norm(to.as_ref()));
    let keys: Vec<PathBuf> = with(|fs| fs.files.keys().filter(|k| k.starts_with(&f)).cloned().collect());
    if keys.is_empty() {
        return if is_dir(&f) { create_dir_all(&t) } else { Err(not_found(&f)) };
    }
    for k in keys {
        let bytes = with(|fs| fs.files.remove(&k)).unwrap_or_default();
        put(t.join(k.strip_prefix(&f).unwrap_or(&k)), bytes);
    }
    Ok(())
}
pub fn copy(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<u64> {
    let bytes = read(from)?;
    let n = bytes.len() as u64;
    put(to, bytes);
    Ok(n)
}
pub fn hard_link(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    if exists(to.as_ref()) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "exists"));
    }
    copy(from, to).map(|_| ())
}
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    if exists(path.as_ref()) { Ok(norm(path.as_ref())) } else { Err(not_found(path.as_ref())) }
}
pub fn read_link(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{}: not a symlink", path.as_ref().display())))
}
pub fn set_permissions(_path: impl AsRef<Path>, _perm: Permissions) -> io::Result<()> {
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Permissions;
impl Permissions {
    pub fn readonly(&self) -> bool {
        false
    }
    pub fn set_readonly(&mut self, _readonly: bool) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileType {
    dir: bool,
}
impl FileType {
    pub fn is_dir(&self) -> bool {
        self.dir
    }
    pub fn is_file(&self) -> bool {
        !self.dir
    }
    pub fn is_symlink(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug)]
pub struct Metadata {
    dir: bool,
    len: u64,
}
impl Metadata {
    pub fn is_dir(&self) -> bool {
        self.dir
    }
    pub fn is_file(&self) -> bool {
        !self.dir
    }
    pub fn is_symlink(&self) -> bool {
        false
    }
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn file_type(&self) -> FileType {
        FileType { dir: self.dir }
    }
    pub fn permissions(&self) -> Permissions {
        Permissions
    }
    pub fn modified(&self) -> io::Result<SystemTime> {
        Ok(SystemTime::UNIX_EPOCH)
    }
}

pub fn metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    let p = norm(path.as_ref());
    with(|fs| {
        if let Some(b) = fs.files.get(&p) {
            Ok(Metadata { dir: false, len: b.len() as u64 })
        } else if is_dir_in(fs, &p) {
            Ok(Metadata { dir: true, len: 0 })
        } else {
            Err(not_found(&p))
        }
    })
}
pub fn symlink_metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    metadata(path)
}

pub struct DirEntry {
    path: PathBuf,
    dir: bool,
}
impl DirEntry {
    pub fn path(&self) -> PathBuf {
        self.path.clone()
    }
    pub fn file_name(&self) -> std::ffi::OsString {
        self.path.file_name().unwrap_or_default().to_owned()
    }
    pub fn file_type(&self) -> io::Result<FileType> {
        Ok(FileType { dir: self.dir })
    }
    pub fn metadata(&self) -> io::Result<Metadata> {
        metadata(&self.path)
    }
}
pub type ReadDir = std::vec::IntoIter<io::Result<DirEntry>>;

pub fn read_dir(path: impl AsRef<Path>) -> io::Result<ReadDir> {
    let p = norm(path.as_ref());
    with(|fs| {
        if !is_dir_in(fs, &p) {
            return Err(not_found(&p));
        }
        let mut out: BTreeMap<PathBuf, bool> = BTreeMap::new();
        for k in fs.files.keys().chain(fs.dirs.iter()) {
            if let Ok(rest) = k.strip_prefix(&p)
                && let Some(first) = rest.components().next()
            {
                let child = p.join(first);
                let is_dir = rest.components().count() > 1 || fs.dirs.contains(k) && !fs.files.contains_key(k);
                let e = out.entry(child).or_insert(false);
                *e |= is_dir;
            }
        }
        Ok(out.into_iter().map(|(path, dir)| Ok(DirEntry { path, dir })).collect::<Vec<_>>().into_iter())
    })
}

/// Open file: reads/writes an in-memory buffer; written data reaches the map on flush/drop.
pub struct File {
    path: PathBuf,
    data: Vec<u8>,
    pos: u64,
    writable: bool,
    dirty: bool,
}

impl File {
    pub fn open(path: impl AsRef<Path>) -> io::Result<File> {
        OpenOptions::new().read(true).open(path)
    }
    pub fn create(path: impl AsRef<Path>) -> io::Result<File> {
        OpenOptions::new().write(true).create(true).truncate(true).open(path)
    }
    pub fn metadata(&self) -> io::Result<Metadata> {
        Ok(Metadata { dir: false, len: self.data.len() as u64 })
    }
    pub fn sync_all(&self) -> io::Result<()> {
        Ok(())
    }
    pub fn set_len(&mut self, size: u64) -> io::Result<()> {
        self.data.resize(size as usize, 0);
        self.dirty = true;
        Ok(())
    }
    pub fn try_clone(&self) -> io::Result<File> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "File::try_clone in-memory"))
    }
}

impl Read for File {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let start = (self.pos as usize).min(self.data.len());
        let n = buf.len().min(self.data.len() - start);
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        self.pos += n as u64;
        Ok(n)
    }
}
impl Read for &File {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let start = (self.pos as usize).min(self.data.len());
        let n = buf.len().min(self.data.len() - start);
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        Ok(n)
    }
}
impl Write for File {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.writable {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "file not open for writing"));
        }
        let end = self.pos as usize + buf.len();
        if self.data.len() < end {
            self.data.resize(end, 0);
        }
        self.data[self.pos as usize..end].copy_from_slice(buf);
        self.pos = end as u64;
        self.dirty = true;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.dirty {
            put(&self.path, self.data.clone());
            self.dirty = false;
        }
        Ok(())
    }
}
impl Seek for File {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let new = match from {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::End(n) => self.data.len() as i64 + n,
            SeekFrom::Current(n) => self.pos as i64 + n,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}
impl Drop for File {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[derive(Clone, Debug, Default)]
pub struct OpenOptions {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
}
impl OpenOptions {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn read(&mut self, v: bool) -> &mut Self {
        self.read = v;
        self
    }
    pub fn write(&mut self, v: bool) -> &mut Self {
        self.write = v;
        self
    }
    pub fn append(&mut self, v: bool) -> &mut Self {
        self.append = v;
        self.write = true;
        self
    }
    pub fn truncate(&mut self, v: bool) -> &mut Self {
        self.truncate = v;
        self
    }
    pub fn create(&mut self, v: bool) -> &mut Self {
        self.create = v;
        self
    }
    /// Matches `paths::fs_mode::OpenOptionsExt::unix_mode`; no modes in memory.
    pub fn unix_mode(&mut self, _mode: u32) -> &mut Self {
        self
    }
    pub fn create_new(&mut self, v: bool) -> &mut Self {
        self.create_new = v;
        self
    }
    pub fn open(&self, path: impl AsRef<Path>) -> io::Result<File> {
        let p = norm(path.as_ref());
        let existing = get(&p);
        if self.create_new && existing.is_some() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "file exists"));
        }
        if existing.is_none() && !(self.create || self.create_new) {
            return Err(not_found(&p));
        }
        let is_new = existing.is_none();
        let mut data = existing.unwrap_or_default();
        let dirty = self.truncate || is_new;
        if self.truncate {
            data.clear();
        }
        let pos = if self.append { data.len() as u64 } else { 0 };
        let mut file = File { path: p, data, pos, writable: self.write, dirty };
        if self.write && dirty {
            file.flush()?;
        }
        Ok(file)
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_roundtrip() {
        put("/cfg/a.json", b"{}".to_vec());
        put("/tmp/x", b"no".to_vec());
        let snap = snapshot();
        remove_dir_all("/cfg").unwrap();
        restore(&snap);
        assert_eq!(get("/cfg/a.json").unwrap(), b"{}");
        assert!(get("/tmp/x").is_some()); // still there, but it was not snapshotted
        assert!(!String::from_utf8_lossy(&snap).contains("/tmp/x"));
    }

    #[test]
    fn roundtrip() {
        write("/a/b.txt", "hi").unwrap();
        assert_eq!(read_to_string("/a/b.txt").unwrap(), "hi");
        rename("/a/b.txt", "/a/c.txt").unwrap();
        assert!(!exists("/a/b.txt") && is_file("/a/c.txt") && is_dir("/a"));
        let names: Vec<_> = read_dir("/a").unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("c.txt")]);
        let mut f = File::create("/a/d.bin").unwrap();
        f.write_all(b"xyz").unwrap();
        drop(f);
        let mut s = String::new();
        File::open("/a/d.bin").unwrap().read_to_string(&mut s).unwrap();
        assert_eq!(s, "xyz");
        assert!(read("/nope").is_err());
        create_dir_all("/q/r/s").unwrap();
        assert!(is_dir("/q/r"));
        remove_dir_all("/q").unwrap();
        assert!(!exists("/q/r"));
    }

    #[test]
    fn engine_selection_is_neither_saved_nor_restored() {
        put("/home/u/.config/slicenv/engines.json", b"{\"active\":{\"kind\":\"orca\"}}".to_vec());
        put("/home/u/.local/share/slicenv/engines/orca/1/x", b"x".to_vec());
        put("/home/u/.config/slicenv/preferences.json", b"{}".to_vec());
        let blob = snapshot();
        let text = String::from_utf8_lossy(&blob).into_owned();
        assert!(text.contains("preferences.json") && !text.contains("engines"));
        // A blob saved by an older build that did carry the files.
        let mut old = Vec::new();
        for (name, body) in [("/o/engines.json", &b"{}"[..]), ("/o/engines/orca/y", b"y"), ("/o/keep.json", b"k")] {
            old.extend((name.len() as u32).to_le_bytes());
            old.extend(name.as_bytes());
            old.extend((body.len() as u64).to_le_bytes());
            old.extend(body);
        }
        restore(&old);
        assert!(!exists("/o/engines.json") && !exists("/o/engines/orca/y") && is_file("/o/keep.json"));
    }
}
