//! Secret-safe export of the application's Unified Logging stream.
//! Filesystem/process boundaries are injectable; call create on a worker.
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SUBSYSTEM: &str = "dev.mydbms.rune";
pub const LOG_EXECUTABLE: &str = "/usr/bin/log";
pub const MAXIMUM_SNAPSHOT_COUNT: usize = 10;
pub const MAXIMUM_SNAPSHOT_BYTES: u64 = 25 * 1024 * 1024;

pub fn command_arguments() -> Vec<OsString> {
    let mut arguments: Vec<OsString> = [
        "show",
        "--style",
        "compact",
        "--info",
        "--debug",
        "--last",
        "1h",
        "--predicate",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    arguments.push(format!("subsystem == \"{SUBSYSTEM}\"").into());
    arguments
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplicationLogError {
    CommandFailed(i32),
    UnableToOpen,
    Io,
    // why: constructed by the non-macOS `open_command` branch; kept so the
    // cross-platform error contract and its Display arm stay intact on macOS.
    #[allow(dead_code)]
    UnsupportedPlatform,
}
impl std::fmt::Display for ApplicationLogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CommandFailed(n) => {
                write!(f, "macOS could not read the application log (status {n}).")
            }
            Self::UnableToOpen => f.write_str("The application log snapshot could not be opened."),
            Self::Io => f.write_str("The application log snapshot could not be created."),
            Self::UnsupportedPlatform => {
                f.write_str("Application log snapshots are supported only on macOS.")
            }
        }
    }
}
impl std::error::Error for ApplicationLogError {}

pub trait LogFileSystem: Send + Sync {
    fn create_dir(&self, path: &Path) -> io::Result<()>;
    fn create_private_file(&self, path: &Path) -> io::Result<File>;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove(&self, path: &Path) -> io::Result<()>;
    fn list(&self, path: &Path) -> io::Result<Vec<PathBuf>>;
    fn size(&self, path: &Path) -> io::Result<u64>;
}
pub trait LogProcessRunner: Send + Sync {
    fn run(
        &self,
        executable: &Path,
        arguments: &[OsString],
        stdout: Option<&mut File>,
    ) -> io::Result<i32>;
}

#[derive(Default)]
pub struct SystemLogFileSystem;
impl LogFileSystem for SystemLogFileSystem {
    fn create_dir(&self, p: &Path) -> io::Result<()> {
        fs::create_dir_all(p)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(p, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
    fn create_private_file(&self, p: &Path) -> io::Result<File> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(p)
        }
        #[cfg(not(unix))]
        {
            OpenOptions::new().write(true).create_new(true).open(p)
        }
    }
    fn rename(&self, a: &Path, b: &Path) -> io::Result<()> {
        fs::rename(a, b)
    }
    fn remove(&self, p: &Path) -> io::Result<()> {
        fs::remove_file(p)
    }
    fn list(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        fs::read_dir(p)?.map(|e| e.map(|e| e.path())).collect()
    }
    fn size(&self, p: &Path) -> io::Result<u64> {
        Ok(fs::metadata(p)?.len())
    }
}
#[derive(Default)]
pub struct SystemLogProcessRunner;
impl LogProcessRunner for SystemLogProcessRunner {
    fn run(
        &self,
        executable: &Path,
        args: &[OsString],
        stdout: Option<&mut File>,
    ) -> io::Result<i32> {
        use std::process::{Command, Stdio};
        let mut cmd = Command::new(executable);
        cmd.args(args).stderr(Stdio::null());
        if let Some(file) = stdout {
            cmd.stdout(Stdio::from(file.try_clone()?));
        }
        Ok(cmd.status()?.code().unwrap_or(-1))
    }
}

pub struct ApplicationLogSnapshot<F = SystemLogFileSystem, P = SystemLogProcessRunner> {
    directory: PathBuf,
    files: F,
    process: P,
}
impl ApplicationLogSnapshot<SystemLogFileSystem, SystemLogProcessRunner> {
    pub fn for_current_user() -> Result<Self, ApplicationLogError> {
        let home = std::env::var_os("HOME").ok_or(ApplicationLogError::Io)?;
        Ok(Self::new(
            PathBuf::from(home).join("Library/Logs/MyDBMS Rune"),
            SystemLogFileSystem,
            SystemLogProcessRunner,
        ))
    }
}
impl<F: LogFileSystem, P: LogProcessRunner> ApplicationLogSnapshot<F, P> {
    pub fn new(directory: PathBuf, files: F, process: P) -> Self {
        Self {
            directory,
            files,
            process,
        }
    }
    #[cfg(test)]
    pub fn log_directory(&self) -> &Path {
        &self.directory
    }
    /// Synchronous/worker-callable. As with Swift's detached task, cancelling its awaiting UI task does not stop the subprocess.
    pub fn create(&self) -> Result<PathBuf, ApplicationLogError> {
        self.files
            .create_dir(&self.directory)
            .map_err(|_| ApplicationLogError::Io)?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let stem = format!(
            "mydbms-{ms}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let final_path = self.directory.join(format!("{stem}.log"));
        let partial = self.directory.join(format!(".{stem}.log.partial"));
        let mut output = self
            .files
            .create_private_file(&partial)
            .map_err(|_| ApplicationLogError::Io)?;
        let result = (|| {
            let status = self
                .process
                .run(
                    Path::new(LOG_EXECUTABLE),
                    &command_arguments(),
                    Some(&mut output),
                )
                .map_err(|_| ApplicationLogError::Io)?;
            drop(output);
            if status != 0 {
                return Err(ApplicationLogError::CommandFailed(status));
            }
            self.files
                .rename(&partial, &final_path)
                .map_err(|_| ApplicationLogError::Io)?;
            self.prune();
            Ok(final_path.clone())
        })();
        if result.is_err() {
            let _ = self.files.remove(&partial);
        }
        result
    }
    pub fn prune(&self) {
        let Ok(paths) = self.files.list(&self.directory) else {
            return;
        };
        let mut v: Vec<_> = paths
            .into_iter()
            .filter(|p| {
                !p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                    && p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("mydbms-"))
                    && p.extension().is_some_and(|e| e == "log")
            })
            .collect();
        v.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        let (mut count, mut bytes) = (0, 0_u64);
        for (index, p) in v.into_iter().enumerate() {
            let size = self.files.size(&p).unwrap_or(0);
            // create() returns the newest snapshot's path, so pruning it would leave a dangling result.
            if index == 0
                || (count < MAXIMUM_SNAPSHOT_COUNT
                    && bytes.saturating_add(size) <= MAXIMUM_SNAPSHOT_BYTES)
            {
                count += 1;
                bytes = bytes.saturating_add(size)
            } else {
                let _ = self.files.remove(&p);
            }
        }
    }
    pub fn open(
        &self,
        snapshot: &Path,
        application: Option<&Path>,
    ) -> Result<(), ApplicationLogError> {
        let mut args = Vec::new();
        if let Some(app) = application {
            args.push("-a".into());
            args.push(app.as_os_str().to_owned());
        }
        args.push(snapshot.as_os_str().to_owned());
        self.open_command(&args)
    }
    pub fn reveal_folder(&self) -> Result<(), ApplicationLogError> {
        self.files
            .create_dir(&self.directory)
            .map_err(|_| ApplicationLogError::Io)?;
        self.open_command(&[self.directory.as_os_str().to_owned()])
    }
    fn open_command(&self, args: &[OsString]) -> Result<(), ApplicationLogError> {
        #[cfg(target_os = "macos")]
        {
            let code = self
                .process
                .run(Path::new("/usr/bin/open"), args, None)
                .map_err(|_| ApplicationLogError::UnableToOpen)?;
            if code == 0 {
                Ok(())
            } else {
                Err(ApplicationLogError::UnableToOpen)
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = args;
            Err(ApplicationLogError::UnsupportedPlatform)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn rune_log_retention_has_a_separate_directory() {
        let service = ApplicationLogSnapshot::for_current_user().unwrap();
        assert!(service
            .log_directory()
            .ends_with("Library/Logs/MyDBMS Rune"));
        assert!(!service.log_directory().ends_with("Library/Logs/MyDBMS"));
    }

    #[derive(Clone, Default)]
    struct Fs(Arc<Mutex<Vec<PathBuf>>>);
    impl LogFileSystem for Fs {
        fn create_dir(&self, _: &Path) -> io::Result<()> {
            Ok(())
        }
        fn create_private_file(&self, p: &Path) -> io::Result<File> {
            let f = OpenOptions::new().write(true).open("/dev/null")?;
            self.0.lock().unwrap().push(p.into());
            Ok(f)
        }
        fn rename(&self, a: &Path, b: &Path) -> io::Result<()> {
            let mut v = self.0.lock().unwrap();
            if let Some(x) = v.iter_mut().find(|x| **x == a) {
                *x = b.into()
            }
            Ok(())
        }
        fn remove(&self, p: &Path) -> io::Result<()> {
            self.0.lock().unwrap().retain(|x| x != p);
            Ok(())
        }
        fn list(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn size(&self, _: &Path) -> io::Result<u64> {
            Ok(3)
        }
    }
    #[derive(Clone)]
    struct Proc(i32, Arc<Mutex<Vec<(PathBuf, Vec<OsString>)>>>);
    impl LogProcessRunner for Proc {
        fn run(&self, e: &Path, a: &[OsString], _: Option<&mut File>) -> io::Result<i32> {
            self.1.lock().unwrap().push((e.into(), a.into()));
            Ok(self.0)
        }
    }
    fn fixture(
        code: i32,
    ) -> (
        ApplicationLogSnapshot<Fs, Proc>,
        Arc<Mutex<Vec<(PathBuf, Vec<OsString>)>>>,
        Fs,
    ) {
        let fs = Fs::default();
        let calls = Arc::new(Mutex::new(vec![]));
        (
            ApplicationLogSnapshot::new(
                "/private/logs".into(),
                fs.clone(),
                Proc(code, calls.clone()),
            ),
            calls,
            fs,
        )
    }
    #[cfg(unix)]
    #[test]
    fn real_filesystem_creates_private_directory_and_exclusive_private_file() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!(
            "mydbms-log-permissions-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let fs = SystemLogFileSystem;
        fs.create_dir(&path).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let file_path = path.join("synthetic.partial");
        let file = fs.create_private_file(&file_path).unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert!(fs.create_private_file(&file_path).is_err());
        drop(file);
        std::fs::remove_file(file_path).unwrap();
        std::fs::remove_dir(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn create_dir_repairs_permissions_on_a_pre_existing_loose_directory() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!(
            "mydbms-log-repair-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o755
        );

        SystemLogFileSystem.create_dir(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::remove_dir(&path).unwrap();
    }

    #[test]
    fn query_matches_swift_secret_safe_contract() {
        let a = command_arguments();
        let s: Vec<_> = a.iter().map(|x| x.to_string_lossy()).collect();
        assert_eq!(LOG_EXECUTABLE, "/usr/bin/log");
        assert_eq!(s[0], "show");
        assert!(s.windows(2).any(|x| x == ["--last", "1h"]));
        assert!(s.contains(&"subsystem == \"dev.mydbms.rune\"".into()));
        assert!(!s.contains(&"--process".into()));
    }
    #[test]
    fn process_failure_is_redacted_and_cleans_partial() {
        let (s, c, fs) = fixture(17);
        assert_eq!(s.create(), Err(ApplicationLogError::CommandFailed(17)));
        assert!(ApplicationLogError::CommandFailed(17)
            .to_string()
            .contains("status 17"));
        assert_eq!(c.lock().unwrap()[0].0, Path::new(LOG_EXECUTABLE));
        assert!(fs.0.lock().unwrap().is_empty());
    }
    #[test]
    fn successful_snapshot_is_atomically_renamed_before_retention() {
        let (s, calls, fs) = fixture(0);
        let path = s.create().unwrap();
        assert!(path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("mydbms-"));
        assert_eq!(path.extension().unwrap(), "log");
        let tracked = fs.0.lock().unwrap();
        assert_eq!(tracked.as_slice(), &[path]);
        assert_eq!(calls.lock().unwrap().len(), 1);
    }
    #[test]
    fn retention_keeps_newest_ten_and_ignores_partial() {
        let (s, _, fs) = fixture(0);
        {
            let mut v = fs.0.lock().unwrap();
            for i in 0..12 {
                v.push(format!("/private/logs/mydbms-{i:02}.log").into());
            }
            v.push("/private/logs/.mydbms-x.log.partial".into());
        }
        s.prune();
        let v = fs.0.lock().unwrap();
        assert_eq!(v.len(), 11);
        assert!(!v.iter().any(|p| p.ends_with("mydbms-00.log")));
    }
    #[derive(Clone, Default)]
    struct OversizedFs(Arc<Mutex<Vec<PathBuf>>>);
    impl LogFileSystem for OversizedFs {
        fn create_dir(&self, _: &Path) -> io::Result<()> {
            Ok(())
        }
        fn create_private_file(&self, p: &Path) -> io::Result<File> {
            let f = OpenOptions::new().write(true).open("/dev/null")?;
            self.0.lock().unwrap().push(p.into());
            Ok(f)
        }
        fn rename(&self, a: &Path, b: &Path) -> io::Result<()> {
            let mut v = self.0.lock().unwrap();
            if let Some(x) = v.iter_mut().find(|x| **x == a) {
                *x = b.into()
            }
            Ok(())
        }
        fn remove(&self, p: &Path) -> io::Result<()> {
            self.0.lock().unwrap().retain(|x| x != p);
            Ok(())
        }
        fn list(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn size(&self, _: &Path) -> io::Result<u64> {
            Ok(MAXIMUM_SNAPSHOT_BYTES + 1)
        }
    }
    #[test]
    fn oversized_newest_snapshot_is_kept_so_create_returns_an_existing_path() {
        let fs = OversizedFs::default();
        let calls = Arc::new(Mutex::new(vec![]));
        let s = ApplicationLogSnapshot::new("/private/logs".into(), fs.clone(), Proc(0, calls));
        let path = s.create().unwrap();
        let tracked = fs.0.lock().unwrap();
        assert_eq!(tracked.as_slice(), &[path]);
    }

    #[test]
    fn open_arguments_keep_paths_as_single_arguments() {
        let (s, c, _) = fixture(0);
        let _ = s.open(
            Path::new("/tmp/a log.log"),
            Some(Path::new("/Applications/Editor App.app")),
        );
        let args = &c.lock().unwrap()[0].1;
        assert_eq!(args[0], "-a");
        assert_eq!(args[1], "/Applications/Editor App.app");
        assert_eq!(args[2], "/tmp/a log.log");
    }
    #[derive(Clone, Default)]
    struct FailingFs {
        create_dir: bool,
        private_file: bool,
        rename: bool,
        list: bool,
        removed: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl LogFileSystem for FailingFs {
        fn create_dir(&self, _: &Path) -> io::Result<()> {
            if self.create_dir {
                Err(io::Error::other("directory failure"))
            } else {
                Ok(())
            }
        }
        fn create_private_file(&self, _: &Path) -> io::Result<File> {
            if self.private_file {
                Err(io::Error::other("file failure"))
            } else {
                OpenOptions::new().write(true).open("/dev/null")
            }
        }
        fn rename(&self, _: &Path, _: &Path) -> io::Result<()> {
            if self.rename {
                Err(io::Error::other("rename failure"))
            } else {
                Ok(())
            }
        }
        fn remove(&self, path: &Path) -> io::Result<()> {
            self.removed.lock().unwrap().push(path.to_owned());
            Ok(())
        }
        fn list(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
            if self.list {
                Err(io::Error::other("list failure"))
            } else {
                Ok(Vec::new())
            }
        }
        fn size(&self, _: &Path) -> io::Result<u64> {
            Ok(0)
        }
    }

    #[derive(Clone)]
    struct FailingProcess;
    impl LogProcessRunner for FailingProcess {
        fn run(&self, _: &Path, _: &[OsString], _: Option<&mut File>) -> io::Result<i32> {
            Err(io::Error::other("process failure"))
        }
    }

    #[test]
    fn create_maps_every_filesystem_and_process_failure_to_redacted_io_errors() {
        for files in [
            FailingFs {
                create_dir: true,
                ..FailingFs::default()
            },
            FailingFs {
                private_file: true,
                ..FailingFs::default()
            },
        ] {
            let snapshot = ApplicationLogSnapshot::new(
                "/private/logs".into(),
                files,
                FailingProcess,
            );
            assert_eq!(snapshot.create(), Err(ApplicationLogError::Io));
        }

        let files = FailingFs::default();
        let removed = files.removed.clone();
        let snapshot = ApplicationLogSnapshot::new("/private/logs".into(), files.clone(), FailingProcess);
        assert_eq!(snapshot.create(), Err(ApplicationLogError::Io));
        assert_eq!(removed.lock().unwrap().len(), 1, "partial file must be cleaned");

        let snapshot = ApplicationLogSnapshot::new(
            "/private/logs".into(),
            FailingFs {
                rename: true,
                ..FailingFs::default()
            },
            Proc(0, Arc::new(Mutex::new(Vec::new()))),
        );
        assert_eq!(snapshot.create(), Err(ApplicationLogError::Io));

        let snapshot = ApplicationLogSnapshot::new(
            "/private/logs".into(),
            FailingFs {
                list: true,
                ..FailingFs::default()
            },
            Proc(0, Arc::new(Mutex::new(Vec::new()))),
        );
        assert!(
            snapshot.create().is_ok(),
            "a failed retention listing must not discard the freshly renamed snapshot"
        );
    }

    #[test]
    fn opening_and_revealing_report_a_failed_open_process() {
        let (snapshot, _, _) = fixture(9);
        assert_eq!(
            snapshot.open(Path::new("/tmp/log.log"), None),
            Err(ApplicationLogError::UnableToOpen)
        );
        assert_eq!(
            ApplicationLogError::UnableToOpen.to_string(),
            "The application log snapshot could not be opened."
        );
        assert_eq!(
            ApplicationLogError::Io.to_string(),
            "The application log snapshot could not be created."
        );
        assert_eq!(
            ApplicationLogError::UnsupportedPlatform.to_string(),
            "Application log snapshots are supported only on macOS."
        );

        let snapshot = ApplicationLogSnapshot::new(
            "/private/logs".into(),
            FailingFs {
                create_dir: true,
                ..FailingFs::default()
            },
            Proc(0, Arc::new(Mutex::new(Vec::new()))),
        );
        assert_eq!(snapshot.reveal_folder(), Err(ApplicationLogError::Io));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn default_chosen_app_and_reveal_use_open_process_boundary() {
        let (s, calls, _) = fixture(0);
        let file = Path::new("/tmp/log with spaces.log");
        s.open(file, None).unwrap();
        s.open(file, Some(Path::new("/Applications/Editor App.app")))
            .unwrap();
        s.reveal_folder().unwrap();
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].0, Path::new("/usr/bin/open"));
        assert_eq!(calls[0].1, [OsString::from("/tmp/log with spaces.log")]);
        assert_eq!(
            calls[1].1,
            [
                OsString::from("-a"),
                OsString::from("/Applications/Editor App.app"),
                OsString::from("/tmp/log with spaces.log")
            ]
        );
        assert_eq!(calls[2].1, [OsString::from("/private/logs")]);
    }
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn opening_reports_unsupported_platform_instead_of_succeeding() {
        let (s, _, _) = fixture(0);
        assert_eq!(
            s.open(Path::new("/tmp/log.log"), None),
            Err(ApplicationLogError::UnsupportedPlatform)
        );
    }
}
