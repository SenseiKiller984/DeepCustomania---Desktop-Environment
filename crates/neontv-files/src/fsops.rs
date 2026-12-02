//! File operations for the Storage channel: listing and sorting, copy and
//! move with progress, rename, new folders, the freedesktop.org trash,
//! permanent deletion, and archive extraction. Independent of the UI.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    Folder,
    Image,
    Audio,
    Video,
    Archive,
    Text,
    Code,
    Document,
    Executable,
    Other,
}

impl FileKind {
    /// Freedesktop icon name (the built-in pack aliases these to its art).
    pub fn icon(self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::Image => "image-x-generic",
            Self::Audio => "audio-x-generic",
            Self::Video => "video-x-generic",
            Self::Archive => "package-x-generic",
            Self::Text => "text-x-generic",
            Self::Code => "text-x-script",
            Self::Document => "x-office-document",
            Self::Executable => "application-x-executable",
            Self::Other => "unknown",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Folder => "Folder",
            Self::Image => "Image",
            Self::Audio => "Audio",
            Self::Video => "Video",
            Self::Archive => "Archive",
            Self::Text => "Text",
            Self::Code => "Code",
            Self::Document => "Document",
            Self::Executable => "Program",
            Self::Other => "File",
        }
    }
}

const KINDS: &[(&[&str], FileKind, &str)] = &[
    (
        &["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "tif", "tiff", "avif", "heic", "ico"],
        FileKind::Image,
        "image",
    ),
    (
        &["mp3", "flac", "ogg", "oga", "opus", "wav", "m4a", "aac", "wma", "mod", "xm", "it", "s3m", "mid", "midi"],
        FileKind::Audio,
        "audio",
    ),
    (&["mp4", "mkv", "webm", "avi", "mov", "m4v", "wmv", "flv", "mpg", "mpeg", "ts"], FileKind::Video, "video"),
    (
        &["zip", "tar", "gz", "tgz", "zst", "tzst", "xz", "txz", "bz2", "tbz2", "7z", "rar", "iso", "deb", "rpm"],
        FileKind::Archive,
        "application",
    ),
    (&["txt", "md", "log", "ini", "cfg", "conf", "toml", "yaml", "yml", "csv", "nfo"], FileKind::Text, "text"),
    (
        &[
            "rs", "c", "h", "cpp", "hpp", "py", "sh", "bash", "js", "ts", "go", "java", "lua", "json", "xml", "html",
            "css", "slint",
        ],
        FileKind::Code,
        "text",
    ),
    (
        &["pdf", "odt", "ods", "odp", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "epub", "rtf"],
        FileKind::Document,
        "application",
    ),
    (&["appimage", "exe", "run", "bin", "desktop"], FileKind::Executable, "application"),
];

/// Lower-case extension, treating `.tar.gz` and friends as one.
pub fn extension(name: &str) -> String {
    let lower = name.to_lowercase();
    for double in ["tar.gz", "tar.zst", "tar.xz", "tar.bz2"] {
        if lower.ends_with(&format!(".{double}")) {
            return double.into();
        }
    }
    Path::new(&lower).extension().and_then(|e| e.to_str()).unwrap_or_default().to_owned()
}

pub fn kind_of(name: &str, is_dir: bool, executable: bool) -> FileKind {
    if is_dir {
        return FileKind::Folder;
    }
    let ext = extension(name);
    let last = ext.rsplit('.').next().unwrap_or_default();
    if let Some((_, k, _)) = KINDS.iter().find(|(exts, _, _)| exts.contains(&last)) {
        return *k;
    }
    if executable { FileKind::Executable } else { FileKind::Other }
}

/// A MIME type good enough to match `files.open_with` globs.
pub fn mime_of(name: &str, is_dir: bool) -> String {
    if is_dir {
        return "inode/directory".into();
    }
    let ext = extension(name);
    let last = ext.rsplit('.').next().unwrap_or_default().to_owned();
    match KINDS.iter().find(|(exts, _, _)| exts.contains(&last.as_str())) {
        Some((_, FileKind::Archive, _)) => format!("application/x-{}", if last == "zip" { "zip" } else { "archive" }),
        Some((_, FileKind::Document, _)) if last == "pdf" => "application/pdf".into(),
        Some((_, _, top)) => format!("{top}/{last}"),
        None => "application/octet-stream".into(),
    }
}

/// One directory entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub kind: FileKind,
}

impl Entry {
    pub fn hidden(&self) -> bool {
        self.name.starts_with('.')
    }
}

pub fn entry(path: &Path) -> io::Result<Entry> {
    let lmeta = fs::symlink_metadata(path)?;
    // Follow links for size and type; a dangling link stays a link.
    let meta = fs::metadata(path).unwrap_or_else(|_| lmeta.clone());
    let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    use std::os::unix::fs::PermissionsExt;
    let executable = meta.is_file() && meta.permissions().mode() & 0o111 != 0;
    Ok(Entry {
        kind: kind_of(&name, meta.is_dir(), executable),
        name,
        path: path.to_path_buf(),
        is_dir: meta.is_dir(),
        is_link: lmeta.file_type().is_symlink(),
        size: if meta.is_dir() { 0 } else { meta.len() },
        modified: meta.modified().ok(),
    })
}

pub fn list(dir: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for d in fs::read_dir(dir)? {
        let Ok(d) = d else { continue };
        if let Ok(e) = entry(&d.path())
            && (show_hidden || !e.hidden())
        {
            out.push(e);
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortBy {
    Name,
    Size,
    Modified,
    Type,
}

/// Natural, case-insensitive name order ("file2" before "file10").
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut s = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        s.push(c);
                        it.next();
                    }
                    s
                };
                let (n, m) = (take(&mut x), take(&mut y));
                let (nt, mt) = (n.trim_start_matches('0'), m.trim_start_matches('0'));
                let o = nt.len().cmp(&mt.len()).then_with(|| nt.cmp(mt));
                if o.is_ne() {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o.is_ne() {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

pub fn sort(entries: &mut [Entry], by: SortBy, descending: bool, dirs_first: bool) {
    entries.sort_by(|a, b| {
        let primary = match by {
            SortBy::Name => std::cmp::Ordering::Equal,
            SortBy::Size => a.size.cmp(&b.size),
            SortBy::Modified => a.modified.cmp(&b.modified),
            SortBy::Type => extension(&a.name).cmp(&extension(&b.name)),
        };
        let o = primary.then_with(|| natural_cmp(&a.name, &b.name));
        if descending { o.reverse() } else { o }
    });
    if dirs_first {
        entries.sort_by_key(|e| !e.is_dir);
    }
}

pub fn human_size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", U[i])
    } else {
        format!("{v:.0} {}", U[i])
    }
}

/// A name that does not exist yet in `dir`: `name`, `name (2)`, `name (3)`…
/// keeping the extension.
pub fn unique_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let ext = extension(name);
    let stem = if ext.is_empty() || name.len() <= ext.len() + 1 { name } else { &name[..name.len() - ext.len() - 1] };
    (2..)
        .map(
            |n| {
                if ext.is_empty() { dir.join(format!("{stem} ({n})")) } else { dir.join(format!("{stem} ({n}).{ext}")) }
            },
        )
        .find(|p| fs::symlink_metadata(p).is_err())
        .expect("a free name")
}

/// Check a single file name typed by the user.
pub fn valid_name(name: &str) -> Result<&str, String> {
    let n = name.trim();
    if n.is_empty() || n == "." || n == ".." {
        return Err("give it a name".into());
    }
    if n.contains('/') || n.contains('\0') {
        return Err("names cannot contain “/”".into());
    }
    Ok(n)
}

/// Progress of a long operation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub current: String,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.total_bytes == 0 { 0.0 } else { (self.done_bytes as f64 / self.total_bytes as f64).min(1.0) as f32 }
    }
}

fn tree_size(p: &Path) -> u64 {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => fs::read_dir(p).map(|d| d.flatten().map(|e| tree_size(&e.path())).sum()).unwrap_or(0),
        Ok(m) if m.is_file() => m.len(),
        _ => 0,
    }
}

fn copy_tree(src: &Path, dst: &Path, p: &mut Progress, report: &mut dyn FnMut(&Progress)) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        std::os::unix::fs::symlink(target, dst)?;
    } else if meta.is_dir() {
        fs::create_dir(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()), p, report)?;
        }
        fs::set_permissions(dst, meta.permissions())?;
    } else {
        p.current = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut from = fs::File::open(src)?;
        let mut to = fs::File::create(dst)?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = from.read(&mut buf)?;
            if n == 0 {
                break;
            }
            io::Write::write_all(&mut to, &buf[..n])?;
            p.done_bytes += n as u64;
            report(p);
        }
        fs::set_permissions(dst, meta.permissions())?;
    }
    Ok(())
}

fn refuse_into_itself(src: &Path, dest_dir: &Path) -> io::Result<()> {
    let (s, d) = (src.canonicalize()?, dest_dir.canonicalize()?);
    if d.starts_with(&s) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("cannot put {} inside itself", s.display())));
    }
    Ok(())
}

/// Copy `sources` into `dest_dir`; clashing names get a ` (n)` suffix.
/// Returns the new paths.
pub fn copy_into(sources: &[PathBuf], dest_dir: &Path, report: &mut dyn FnMut(&Progress)) -> io::Result<Vec<PathBuf>> {
    let mut p = Progress { total_bytes: sources.iter().map(|s| tree_size(s)).sum(), ..Progress::default() };
    let mut out = Vec::new();
    for s in sources {
        refuse_into_itself(s, dest_dir)?;
        let name = s.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
        let dst = unique_name(dest_dir, &name.to_string_lossy());
        copy_tree(s, &dst, &mut p, report)?;
        out.push(dst);
    }
    Ok(out)
}

/// Move `sources` into `dest_dir` (rename, or copy and delete across file
/// systems).
pub fn move_into(sources: &[PathBuf], dest_dir: &Path, report: &mut dyn FnMut(&Progress)) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for s in sources {
        refuse_into_itself(s, dest_dir)?;
        if s.parent() == Some(dest_dir) {
            out.push(s.clone());
            continue;
        }
        let name = s.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
        let dst = unique_name(dest_dir, &name.to_string_lossy());
        match fs::rename(s, &dst) {
            Ok(()) => out.push(dst),
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                let copied = copy_into(std::slice::from_ref(s), dest_dir, report)?;
                remove(s)?;
                out.extend(copied);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

pub fn rename(path: &Path, new_name: &str) -> Result<PathBuf, String> {
    let n = valid_name(new_name)?;
    let dst = path.with_file_name(n);
    if dst == path {
        return Ok(dst);
    }
    if fs::symlink_metadata(&dst).is_ok() {
        return Err(format!("“{n}” already exists"));
    }
    fs::rename(path, &dst).map_err(|e| e.to_string())?;
    Ok(dst)
}

pub fn mkdir(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let n = valid_name(name)?;
    let p = dir.join(n);
    fs::create_dir(&p).map_err(|e| e.to_string())?;
    Ok(p)
}

/// Delete permanently.
pub fn remove(path: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    if m.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

/// The user's trash (`$XDG_DATA_HOME/Trash`).
pub fn trash_dir() -> PathBuf {
    neontv_config::xdg::data_home().join("Trash")
}

fn percent_encode(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::new();
    for b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(b) {
            s.push(*b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

fn percent_decode(s: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

fn iso_now() -> String {
    let tm = neontv_assets::clock::local(SystemTime::now());
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", tm.year, tm.month, tm.day, tm.hour, tm.minute, tm.second)
}

/// Move to the trash (freedesktop.org Trash specification, home trash).
pub fn trash(path: &Path, trash: &Path, report: &mut dyn FnMut(&Progress)) -> io::Result<PathBuf> {
    let (files, info) = (trash.join("files"), trash.join("info"));
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;
    let abs = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir()?.join(path) };
    let name = abs.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    // Reserve the info file first (create_new), as the specification asks;
    // clashing names get " (n)".
    let name = name.to_string_lossy().into_owned();
    let mut n = 1u32;
    let (base, info_file) = loop {
        let base = if n == 1 {
            name.clone()
        } else {
            let ext = extension(&name);
            let stem = if ext.is_empty() || name.len() <= ext.len() + 1 {
                name.as_str()
            } else {
                &name[..name.len() - ext.len() - 1]
            };
            if ext.is_empty() { format!("{stem} ({n})") } else { format!("{stem} ({n}).{ext}") }
        };
        n += 1;
        if fs::symlink_metadata(files.join(&base)).is_ok() {
            continue;
        }
        let candidate = info.join(format!("{base}.trashinfo"));
        match fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(mut f) => {
                io::Write::write_all(
                    &mut f,
                    format!("[Trash Info]\nPath={}\nDeletionDate={}\n", percent_encode(&abs), iso_now()).as_bytes(),
                )?;
                break (base, candidate);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    };
    let dst = files.join(&base);
    let moved = match fs::rename(&abs, &dst) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => copy_into(std::slice::from_ref(&abs), &files, report)
            .and_then(|v| {
                if v.first() != Some(&dst) {
                    fs::rename(&v[0], &dst)?;
                }
                remove(&abs)
            }),
        Err(e) => Err(e),
    };
    if let Err(e) = moved {
        let _ = fs::remove_file(&info_file);
        return Err(e);
    }
    Ok(dst)
}

/// A trashed item.
#[derive(Clone, Debug, PartialEq)]
pub struct Trashed {
    pub name: String,
    pub original: PathBuf,
    pub deleted: String,
}

pub fn trash_list(trash: &Path) -> Vec<Trashed> {
    let mut out: Vec<Trashed> = fs::read_dir(trash.join("info"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().into_owned();
            let name = file.strip_suffix(".trashinfo")?.to_owned();
            let text = fs::read_to_string(e.path()).ok()?;
            let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k).map(str::to_owned));
            fs::symlink_metadata(trash.join("files").join(&name)).ok()?;
            Some(Trashed {
                original: percent_decode(&field("Path=")?),
                deleted: field("DeletionDate=").unwrap_or_default(),
                name,
            })
        })
        .collect();
    out.sort_by(|a, b| b.deleted.cmp(&a.deleted));
    out
}

/// Put a trashed item back (into a free name if the original is taken).
pub fn restore(trash: &Path, name: &str) -> io::Result<PathBuf> {
    let item = trash_list(trash)
        .into_iter()
        .find(|t| t.name == name)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{name} is not in the trash")))?;
    let parent = item.original.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(parent)?;
    let dst = unique_name(parent, &item.original.file_name().unwrap_or_default().to_string_lossy());
    fs::rename(trash.join("files").join(name), &dst)?;
    fs::remove_file(trash.join("info").join(format!("{name}.trashinfo")))?;
    Ok(dst)
}

pub fn empty_trash(trash: &Path) -> io::Result<usize> {
    let mut n = 0;
    for sub in ["files", "info"] {
        for e in fs::read_dir(trash.join(sub)).into_iter().flatten().flatten() {
            remove(&e.path())?;
            if sub == "files" {
                n += 1;
            }
        }
    }
    Ok(n)
}

/// Archive formats extracted in process; others go to `tar`/`bsdtar`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    Tar,
    TarGz,
    TarZst,
    TarXz,
    Zip,
    External,
}

pub fn archive_kind(name: &str) -> Option<ArchiveKind> {
    Some(match extension(name).as_str() {
        "tar" => ArchiveKind::Tar,
        "tar.gz" | "tgz" => ArchiveKind::TarGz,
        "tar.zst" | "tzst" => ArchiveKind::TarZst,
        "tar.xz" | "txz" => ArchiveKind::TarXz,
        "zip" => ArchiveKind::Zip,
        "tar.bz2" | "tbz2" | "7z" | "rar" | "iso" => ArchiveKind::External,
        _ => return None,
    })
}

/// The folder an archive extracts into by default: its name without the
/// archive extension, made unique next to it.
pub fn extract_target(archive: &Path) -> PathBuf {
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = extension(&name);
    let stem = if ext.is_empty() { name.clone() } else { name[..name.len() - ext.len() - 1].to_owned() };
    unique_name(archive.parent().unwrap_or(Path::new(".")), if stem.is_empty() { "archive" } else { &stem })
}

/// A path inside an archive that stays inside the target.
fn safe_relative(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// A link target that cannot point outside the archive.
fn safe_link(target: &Path) -> bool {
    !target.is_absolute() && target.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

fn untar(reader: impl Read, dest: &Path, skipped: &mut Vec<String>) -> io::Result<()> {
    let mut ar = tar::Archive::new(reader);
    ar.set_preserve_permissions(true);
    let mut made: HashSet<PathBuf> = HashSet::new();
    for e in ar.entries()? {
        let mut e = e?;
        let path = e.path()?.into_owned();
        let Some(rel) = safe_relative(&path) else {
            skipped.push(path.display().to_string());
            continue;
        };
        let ty = e.header().entry_type();
        if (ty.is_symlink() || ty.is_hard_link()) && !e.link_name()?.as_deref().is_some_and(safe_link) {
            skipped.push(path.display().to_string());
            continue;
        }
        if let Some(parent) = rel.parent()
            && made.insert(parent.to_path_buf())
        {
            fs::create_dir_all(dest.join(parent))?;
        }
        e.unpack_in(dest)?;
    }
    Ok(())
}

fn unzip(file: fs::File, dest: &Path, skipped: &mut Vec<String>) -> io::Result<()> {
    let mut z = zip::ZipArchive::new(file).map_err(io::Error::other)?;
    for i in 0..z.len() {
        let mut f = z.by_index(i).map_err(io::Error::other)?;
        let Some(rel) = f.enclosed_name().and_then(|p| safe_relative(&p)) else {
            skipped.push(f.name().map(|n| n.into_owned()).unwrap_or_default());
            continue;
        };
        let out = dest.join(rel);
        if f.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        if f.is_symlink() {
            let mut target = String::new();
            f.read_to_string(&mut target)?;
            if safe_link(Path::new(&target)) {
                std::os::unix::fs::symlink(&target, &out)?;
            } else {
                skipped.push(f.name().map(|n| n.into_owned()).unwrap_or_default());
            }
            continue;
        }
        let mut w = fs::File::create(&out)?;
        io::copy(&mut f, &mut w)?;
        if let Some(mode) = f.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&out, fs::Permissions::from_mode(mode & 0o777))?;
        }
    }
    Ok(())
}

/// Extract `archive` into `dest` (created). Entries that would escape it
/// (absolute paths, `..`, links pointing outside) are skipped and listed.
pub fn extract(archive: &Path, dest: &Path) -> io::Result<Vec<String>> {
    let kind = archive_kind(&archive.to_string_lossy())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not an archive NeonTV can open"))?;
    fs::create_dir_all(dest)?;
    let mut skipped = Vec::new();
    let file = || fs::File::open(archive).map(io::BufReader::new);
    let result = match kind {
        ArchiveKind::Tar => untar(file()?, dest, &mut skipped),
        ArchiveKind::TarGz => untar(flate2::read::GzDecoder::new(file()?), dest, &mut skipped),
        ArchiveKind::TarZst => untar(zstd::stream::read::Decoder::new(file()?)?, dest, &mut skipped),
        ArchiveKind::TarXz => untar(lzma_rust2::XzReader::new(file()?, true), dest, &mut skipped),
        ArchiveKind::Zip => unzip(fs::File::open(archive)?, dest, &mut skipped),
        ArchiveKind::External => {
            let status =
                std::process::Command::new("bsdtar").arg("-xf").arg(archive).arg("-C").arg(dest).status().or_else(
                    |_| std::process::Command::new("tar").arg("-xf").arg(archive).arg("-C").arg(dest).status(),
                )?;
            if status.success() { Ok(()) } else { Err(io::Error::other(format!("extracting failed ({status})"))) }
        }
    };
    if let Err(e) = result {
        // Leave nothing half-made behind.
        let _ = fs::remove_dir_all(dest);
        return Err(e);
    }
    Ok(skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn kinds_and_names() {
        assert_eq!(kind_of("a.PNG", false, false), FileKind::Image);
        assert_eq!(kind_of("x.tar.gz", false, false), FileKind::Archive);
        assert_eq!(kind_of("run-me", false, true), FileKind::Executable);
        assert_eq!(kind_of("dir.png", true, false), FileKind::Folder);
        assert_eq!(extension("A.Tar.Zst"), "tar.zst");
        assert_eq!(mime_of("song.flac", false), "audio/flac");
        assert_eq!(mime_of("x", true), "inode/directory");
        assert_eq!(human_size(1_500_000), "1.5 MB");
        assert!(valid_name("a/b").is_err() && valid_name("  ").is_err() && valid_name("ok").is_ok());
        let mut names = ["file10", "File2", "file1", "a"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, ["a", "file1", "File2", "file10"]);
    }

    #[test]
    fn list_sort_and_unique_names() {
        let d = tempfile::tempdir().unwrap();
        write(&d.path().join("b.txt"), "12345");
        write(&d.path().join("a.txt"), "1");
        write(&d.path().join(".hidden"), "");
        fs::create_dir(d.path().join("z-dir")).unwrap();
        let mut l = list(d.path(), false).unwrap();
        assert_eq!(l.len(), 3);
        sort(&mut l, SortBy::Name, false, true);
        assert_eq!(l.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["z-dir", "a.txt", "b.txt"]);
        sort(&mut l, SortBy::Size, true, false);
        assert_eq!(l[0].name, "b.txt");
        assert_eq!(list(d.path(), true).unwrap().len(), 4);
        assert_eq!(unique_name(d.path(), "a.txt"), d.path().join("a (2).txt"));
        assert_eq!(unique_name(d.path(), "z-dir"), d.path().join("z-dir (2)"));
        assert_eq!(unique_name(d.path(), "new"), d.path().join("new"));
    }

    #[test]
    fn copy_move_rename_mkdir() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        write(&src.join("one.txt"), "one");
        write(&src.join("sub/two.txt"), "two");
        std::os::unix::fs::symlink("one.txt", src.join("link")).unwrap();
        let dest = d.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let mut reports = 0;
        let out = copy_into(std::slice::from_ref(&src), &dest, &mut |_| reports += 1).unwrap();
        assert_eq!(out, [dest.join("src")]);
        assert_eq!(fs::read_to_string(dest.join("src/sub/two.txt")).unwrap(), "two");
        assert!(fs::symlink_metadata(dest.join("src/link")).unwrap().file_type().is_symlink());
        assert!(reports >= 2);
        // Again: a second copy with a suffix; never into itself.
        let again = copy_into(std::slice::from_ref(&src), &dest, &mut |_| {}).unwrap();
        assert_eq!(again, [dest.join("src (2)")]);
        assert!(copy_into(std::slice::from_ref(&src), &src.join("sub"), &mut |_| {}).is_err());

        let moved = move_into(&[dest.join("src (2)")], d.path(), &mut |_| {}).unwrap();
        assert_eq!(moved, [d.path().join("src (2)")]);
        let r = rename(&moved[0], "renamed").unwrap();
        assert!(r.is_dir());
        assert!(rename(&r, "src").is_err(), "taken");
        assert!(mkdir(d.path(), "made").unwrap().is_dir());
        assert!(mkdir(d.path(), "made").is_err());
    }

    #[test]
    fn trash_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("Trash");
        let f = d.path().join("docs/my file%.txt");
        write(&f, "x");
        let g = d.path().join("other/my file%.txt");
        write(&g, "y");
        trash(&f, &bin, &mut |_| {}).unwrap();
        trash(&g, &bin, &mut |_| {}).unwrap();
        assert!(!f.exists() && !g.exists());
        let items = trash_list(&bin);
        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|t| t.original == f));
        let info = fs::read_to_string(bin.join("info/my file%.txt.trashinfo")).unwrap();
        assert!(info.contains("my%20file%25.txt") && info.contains("DeletionDate="));
        let first = items.iter().find(|t| t.original == f).unwrap().name.clone();
        assert_eq!(restore(&bin, &first).unwrap(), f);
        assert_eq!(fs::read_to_string(&f).unwrap(), "x");
        assert_eq!(empty_trash(&bin).unwrap(), 1);
        assert!(trash_list(&bin).is_empty());
    }

    #[test]
    fn archives() {
        let d = tempfile::tempdir().unwrap();
        // tar.gz with a normal file, a nested file, an escaping path and an escaping link.
        let tgz = d.path().join("pack.tar.gz");
        {
            let enc = flate2::write::GzEncoder::new(fs::File::create(&tgz).unwrap(), flate2::Compression::fast());
            let mut b = tar::Builder::new(enc);
            let mut add = |path: &str, data: &[u8]| {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                b.append_data(&mut h, path, data).unwrap();
            };
            add("top.txt", b"top");
            add("dir/inner.txt", b"inner");
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            h.set_cksum();
            b.append_link(&mut h, "evil-link", "/etc/passwd").unwrap();
            b.into_inner().unwrap().finish().unwrap();
        }
        let target = extract_target(&tgz);
        assert_eq!(target, d.path().join("pack"));
        let skipped = extract(&tgz, &target).unwrap();
        assert_eq!(fs::read_to_string(target.join("dir/inner.txt")).unwrap(), "inner");
        assert_eq!(skipped, ["evil-link"]);
        assert!(fs::symlink_metadata(target.join("evil-link")).is_err());
        assert_eq!(extract_target(&tgz), d.path().join("pack (2)"));

        // zip
        let zp = d.path().join("z.zip");
        {
            let mut w = zip::ZipWriter::new(fs::File::create(&zp).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            w.start_file("a/b.txt", opts).unwrap();
            io::Write::write_all(&mut w, b"zipped").unwrap();
            w.finish().unwrap();
        }
        let zt = extract_target(&zp);
        extract(&zp, &zt).unwrap();
        assert_eq!(fs::read_to_string(zt.join("a/b.txt")).unwrap(), "zipped");

        // A broken archive leaves nothing behind.
        let bad = d.path().join("bad.tar.gz");
        fs::write(&bad, b"not gzip").unwrap();
        let bt = extract_target(&bad);
        assert!(extract(&bad, &bt).is_err());
        assert!(!bt.exists());
        assert!(archive_kind("notes.txt").is_none());
    }
}
