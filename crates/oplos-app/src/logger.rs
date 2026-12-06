use log::{LevelFilter, Log, Metadata, Record};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_LOG_BYTES: u64 = 512 * 1024;

struct FileLogger {
    path: PathBuf,
    file: Mutex<Option<File>>,
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let mut guard = match self.file.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if let Some(ref mut f) = *guard {
            let _ = writeln!(f, "[{}] {} - {}", record.level(), record.target(), record.args());
            if let Ok(meta) = f.metadata() {
                if meta.len() >= MAX_LOG_BYTES {
                    drop(guard);
                    self.rotate();
                }
            }
        }
    }

    fn flush(&self) {
        if let Ok(mut guard) = self.file.lock() {
            if let Some(ref mut f) = *guard {
                let _ = f.flush();
            }
        }
    }
}

impl FileLogger {
    fn rotate(&self) {
        let mut guard = match self.file.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        *guard = None;
        let p2 = self.path.with_extension("log.2");
        let p1 = self.path.with_extension("log.1");
        let _ = fs::remove_file(&p2);
        let _ = fs::rename(&p1, &p2);
        let _ = fs::rename(&self.path, &p1);
        *guard = OpenOptions::new().create(true).append(true).open(&self.path).ok();
    }
}

pub fn init_logging(logs_dir: &Path) {
    let _ = fs::create_dir_all(logs_dir);
    let log_path = logs_dir.join("oplos.log");
    let file = OpenOptions::new().create(true).append(true).open(&log_path).ok();
    let logger = Box::new(FileLogger {
        path: log_path.clone(),
        file: Mutex::new(file),
    });
    if log::set_boxed_logger(logger).is_ok() {
        log::set_max_level(LevelFilter::Warn);
    }

    let panic_path = logs_dir.join("oplos-panic.log");
    std::panic::set_hook(Box::new(move |info| {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&panic_path) {
            let _ = writeln!(f, "PANIC: {info}");
        }
    }));
}
