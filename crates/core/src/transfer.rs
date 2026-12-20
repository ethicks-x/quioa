//! Upload/download queue. Worker threads exist only while there is work.

use std::{
    collections::{HashSet, VecDeque},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use futures::channel::mpsc;

use crate::s3::{Cancel, Client, Error, MIB, Object, Result, Watched};

const WORKERS: usize = 2;
const MULTIPART_ABOVE: u64 = 16 * MIB;
const MAX_PARTS: u64 = 10_000;
const MAX_OBJECT: u64 = 5 * 1024 * 1024 * MIB;

#[derive(Clone, Debug)]
pub enum Work {
    Upload {
        path: PathBuf,
        key: String,
    },
    Download {
        key: String,
        dest: PathBuf,
        replace: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Queued,
    Running,
    Done,
    Cancelled,
    Failed(String),
}

pub struct Job {
    pub id: u64,
    pub name: String,
    pub work: Work,
    client: Client,
    pub cancel: Cancel,
    done: AtomicU64,
    total: AtomicU64,
    state: Mutex<State>,
}

impl Job {
    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }
    pub fn progress(&self) -> (u64, u64) {
        (
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }
    pub fn is_upload(&self) -> bool {
        matches!(self.work, Work::Upload { .. })
    }
    pub fn is_active(&self) -> bool {
        matches!(*self.state.lock().unwrap(), State::Queued | State::Running)
    }
    /// Changes the state unless the job already ended.
    fn set(&self, state: State) {
        let mut current = self.state.lock().unwrap();
        if matches!(*current, State::Queued | State::Running) {
            *current = state;
        }
    }
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Arc<Job>>,
    workers: usize,
}

#[derive(Clone)]
pub struct Manager {
    queue: Arc<Mutex<Queue>>,
    /// Holds at most one pending wake-up, so fast progress can't pile up.
    wake: mpsc::Sender<()>,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl Manager {
    pub fn new() -> (Self, mpsc::Receiver<()>) {
        let (wake, receiver) = mpsc::channel(0);
        let queue = Arc::default();
        (Self { queue, wake }, receiver)
    }

    fn wake(&self) {
        let _ = self.wake.clone().try_send(());
    }

    pub fn add(&self, client: &Client, work: Work) -> Arc<Job> {
        let name = match &work {
            Work::Upload { path, .. } => path.file_name().map(|n| n.to_string_lossy().into_owned()),
            Work::Download { key, .. } => key.rsplit('/').next().map(str::to_owned),
        };
        let job = Arc::new(Job {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            name: name.unwrap_or_default(),
            work,
            client: client.clone(),
            cancel: Cancel::default(),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            state: Mutex::new(State::Queued),
        });
        let mut queue = self.queue.lock().unwrap();
        queue.waiting.push_back(job.clone());
        if queue.workers < WORKERS {
            queue.workers += 1;
            let manager = self.clone();
            std::thread::spawn(move || manager.work());
        }
        job
    }

    pub fn cancel(&self, job: &Job) {
        job.cancel.cancel();
        let mut state = job.state.lock().unwrap();
        if *state == State::Queued {
            *state = State::Cancelled;
        }
        drop(state);
        self.wake();
    }

    fn work(&self) {
        loop {
            let job = {
                let mut queue = self.queue.lock().unwrap();
                match queue.waiting.pop_front() {
                    Some(job) => job,
                    None => {
                        queue.workers -= 1;
                        return;
                    }
                }
            };
            if job.cancel.is_cancelled() {
                continue;
            }
            job.set(State::Running);
            self.wake();
            let progress = |n: u64| {
                job.done.fetch_add(n, Ordering::Relaxed);
                self.wake();
            };
            let result = match &job.work {
                Work::Upload { path, key } => upload(&job, path, key, &progress),
                Work::Download { key, dest, replace } => {
                    download(&job, key, dest, *replace, &progress)
                }
            };
            job.set(match result {
                Ok(()) => State::Done,
                Err(_) if job.cancel.is_cancelled() => State::Cancelled,
                Err(e) => State::Failed(e.to_string()),
            });
            self.wake();
        }
    }
}

fn io_error(path: &Path) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| Error::Other(format!("{}: {e}", path.display()))
}

fn download(
    job: &Job,
    key: &str,
    dest: &Path,
    replace: bool,
    progress: &dyn Fn(u64),
) -> Result<()> {
    let dir = dest.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(io_error(dir))?;
    let (reader, length) = job.client.get(key, None)?;
    job.total.store(length.unwrap_or(0), Ordering::Relaxed);

    let part = dir.join(format!(".quioa-{}-{}.part", std::process::id(), job.id));
    let result = (|| {
        let mut file = File::create_new(&part).map_err(io_error(&part))?;
        let mut reader = Watched {
            inner: reader,
            cancel: &job.cancel,
            progress,
        };
        let mut buf = vec![0; 64 * 1024];
        let mut written = 0;
        loop {
            let n = reader.read(&mut buf).map_err(Error::from_io)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(io_error(dest))?;
            written += n as u64;
        }
        if length.is_some_and(|l| l != written) {
            return Err(Error::Other("The connection closed early".into()));
        }
        file.sync_all().map_err(io_error(dest))?;
        drop(file);
        if !replace && dest.symlink_metadata().is_ok() {
            return Err(Error::Other(format!("{} already exists", dest.display())));
        }
        fs::rename(&part, dest).map_err(io_error(dest))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

fn upload(job: &Job, path: &Path, key: &str, progress: &dyn Fn(u64)) -> Result<()> {
    let mut file = File::open(path).map_err(io_error(path))?;
    let meta = file.metadata().map_err(io_error(path))?;
    if !meta.is_file() {
        return Err(Error::Other("Not a regular file".into()));
    }
    let size = meta.len();
    if size > MAX_OBJECT {
        return Err(Error::Other("Larger than the 5 TiB S3 limit".into()));
    }
    job.total.store(size, Ordering::Relaxed);
    let mime = mime(path);
    if size <= MULTIPART_ABOVE {
        let mut body = Watched {
            inner: file,
            cancel: &job.cancel,
            progress,
        };
        return job.client.put(key, &mut body, size, mime);
    }

    let id = job.client.multipart_create(key, mime)?;
    let result = (|| {
        let part_size = part_size(size);
        let mut etags = Vec::new();
        let mut offset = 0;
        while offset < size {
            job.cancel.check()?;
            let len = part_size.min(size - offset);
            file.seek(SeekFrom::Start(offset)).map_err(io_error(path))?;
            let mut body = Watched {
                inner: &mut file,
                cancel: &job.cancel,
                progress,
            };
            let number = etags.len() as u16 + 1;
            etags.push(
                job.client
                    .multipart_part(key, &id, number, &mut body, len)?,
            );
            offset += len;
        }
        job.cancel.check()?;
        job.client.multipart_complete(key, &id, &etags)
    })();
    if result.is_err() {
        // Unfinished parts are invisible but still billed.
        let _ = job.client.multipart_abort(key, &id);
    }
    result
}

/// 8 MiB, or the smallest whole MiB that fits the file in 10,000 parts.
pub fn part_size(size: u64) -> u64 {
    (size.div_ceil(MAX_PARTS).div_ceil(MIB) * MIB).max(8 * MIB)
}

fn mime(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext.to_ascii_lowercase().as_str() {
        "txt" | "log" => "text/plain; charset=utf-8",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

/// Turns the part of a key below the chosen folder into a safe relative path.
pub fn safe_path(relative: &str) -> PathBuf {
    let path: PathBuf = relative
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| match s {
            "." | ".." => "_".to_owned(),
            s if cfg!(windows) => windows_name(s),
            s => s.replace(['\0', '\\'], "_"),
        })
        .collect();
    if path.as_os_str().is_empty() {
        "_".into()
    } else {
        path
    }
}

/// Makes one part of a path safe on Windows. There `C:` would leave the folder,
/// `a:b` is a hidden stream of `a`, and names such as `NUL` are devices.
fn windows_name(name: &str) -> String {
    let mut name = name.replace(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c), "_");
    // Windows drops these, so the file would get another name.
    if name.ends_with(['.', ' ']) {
        name.pop();
        name.push('_');
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_uppercase();
    let numbered = ["COM", "LPT"].iter().any(|device| {
        stem.strip_prefix(device).is_some_and(|n| {
            let mut n = n.chars();
            matches!(n.next(), Some('0'..='9' | '¹' | '²' | '³')) && n.next().is_none()
        })
    });
    if numbered || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) {
        name.insert(0, '_');
    }
    name
}

/// Work to do, plus how many items would replace something.
pub struct Plan {
    pub items: Vec<(Work, bool)>,
}
impl Plan {
    pub fn conflicts(&self) -> usize {
        self.items.iter().filter(|(_, exists)| *exists).count()
    }
}

/// Plans downloading `keys` (folders end in `/`) from `prefix` into `dir`.
pub fn plan_download(
    client: &Client,
    prefix: &str,
    keys: &[String],
    dir: &Path,
    cancel: &Cancel,
) -> Result<Plan> {
    let mut objects = Vec::new();
    for key in keys {
        if key.ends_with('/') {
            objects.extend(client.list_all(key, cancel)?);
        } else {
            objects.push(Object {
                key: key.clone(),
                size: 0,
            });
        }
    }
    let mut items = Vec::new();
    let mut taken = HashSet::new();
    for object in objects {
        let relative = object.key.strip_prefix(prefix).unwrap_or(&object.key);
        let mut dest = dir.join(safe_path(relative));
        if object.key.ends_with('/') {
            // Folder placeholder: make the folder, there is nothing to fetch.
            fs::create_dir_all(&dest).map_err(io_error(&dest))?;
            continue;
        }
        // Different keys can sanitise to the same path.
        let original = dest.clone();
        let mut n = 2;
        while !taken.insert(dest.clone()) {
            let name = original.file_name().unwrap_or_default().to_string_lossy();
            dest = original.with_file_name(format!("{name} ({n})"));
            n += 1;
        }
        let exists = dest.symlink_metadata().is_ok();
        items.push((
            Work::Download {
                key: object.key,
                dest,
                replace: exists,
            },
            exists,
        ));
    }
    Ok(Plan { items })
}

/// Plans uploading files and folders into `prefix`. Symlinks inside folders
/// are skipped so an upload can't leave the folder that was chosen.
pub fn plan_upload(
    client: &Client,
    prefix: &str,
    paths: &[PathBuf],
    cancel: &Cancel,
) -> Result<Plan> {
    let mut items = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::Other(format!("{} has no usable name", path.display())))?;
        if path.is_dir() {
            let root = format!("{prefix}{name}/");
            let existing: HashSet<String> = client
                .list_all(&root, cancel)?
                .into_iter()
                .map(|o| o.key)
                .collect();
            let mut pending = vec![(path.clone(), root)];
            while let Some((dir, key)) = pending.pop() {
                cancel.check()?;
                for entry in fs::read_dir(&dir).map_err(io_error(&dir))? {
                    let entry = entry.map_err(io_error(&dir))?;
                    let kind = entry.file_type().map_err(io_error(&dir))?;
                    let name = entry.file_name().into_string().map_err(|_| {
                        Error::Other(format!(
                            "{} has a name that is not valid UTF-8",
                            entry.path().display()
                        ))
                    })?;
                    if kind.is_dir() {
                        pending.push((entry.path(), format!("{key}{name}/")));
                    } else if kind.is_file() {
                        let key = format!("{key}{name}");
                        let exists = existing.contains(&key);
                        items.push((
                            Work::Upload {
                                path: entry.path(),
                                key,
                            },
                            exists,
                        ));
                    }
                }
            }
        } else {
            let key = format!("{prefix}{name}");
            let exists = client.head(&key)?.is_some();
            items.push((
                Work::Upload {
                    path: path.clone(),
                    key,
                },
                exists,
            ));
        }
    }
    Ok(Plan { items })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_the_folder() {
        assert_eq!(safe_path("a/b.txt"), Path::new("a/b.txt"));
        assert_eq!(safe_path("../../etc/passwd"), Path::new("_/_/etc/passwd"));
        assert_eq!(safe_path("/etc//passwd"), Path::new("etc/passwd"));
        assert_eq!(safe_path("a\\..\\b"), Path::new("a_.._b"));
        assert_eq!(safe_path("//"), Path::new("_"));
    }

    #[test]
    fn windows_names_are_plain_files() {
        for (name, safe) in [
            ("photo 1.jpg", "photo 1.jpg"),
            ("C:", "C_"),
            ("a.txt:stream", "a.txt_stream"),
            ("..\\x", ".._x"),
            ("a?*\n", "a___"),
            ("a. .", "a. _"),
            ("nul", "_nul"),
            ("Com1.txt", "_Com1.txt"),
            ("AUX .txt", "_AUX .txt"),
            ("COM10", "COM10"),
            ("console", "console"),
        ] {
            assert_eq!(windows_name(name), safe);
        }
    }

    #[test]
    fn parts_fit_the_limit() {
        assert_eq!(part_size(17 * MIB), 8 * MIB);
        for size in [80_000 * MIB, 80_000 * MIB + 1, MAX_OBJECT] {
            let part = part_size(size);
            assert!(size.div_ceil(part) <= MAX_PARTS);
            assert!(part <= 5 * 1024 * MIB && part.is_multiple_of(MIB));
        }
    }
}
