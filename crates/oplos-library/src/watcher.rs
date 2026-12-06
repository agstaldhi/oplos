use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::Path;
use std::sync::mpsc::Sender;

pub struct LibraryWatcher {
    watcher: RecommendedWatcher,
    watched: Vec<String>,
}

impl LibraryWatcher {
    pub fn new(on_change: Sender<()>) -> Result<Self, String> {
        let watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| {
                if let Ok(ev) = res {
                    if ev.kind.is_create() || ev.kind.is_modify() || ev.kind.is_remove() {
                        let _ = on_change.send(());
                    }
                }
            },
            Config::default(),
        )
        .map_err(|e| format!("gagal inisialisasi file watcher: {e}"))?;

        Ok(Self {
            watcher,
            watched: Vec::new(),
        })
    }

    pub fn sync_folders(&mut self, folders: &[String]) {
        for old in self.watched.drain(..) {
            let _ = self.watcher.unwatch(Path::new(&old));
        }
        for folder in folders {
            let p = Path::new(folder);
            if p.exists() && self.watcher.watch(p, RecursiveMode::Recursive).is_ok() {
                self.watched.push(folder.clone());
            }
        }
    }
}
