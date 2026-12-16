// Mises à jour automatiques via les Releases GitHub.
// - Version installée (NSIS) : vérification dès le lancement, téléchargement en arrière-plan, puis installation
//   (barre de progression de l'installeur, sans question) et relance automatique au clic sur « Redémarrer ».
// - Version portable (exécutable seul) : impossible de se remplacer elle-même → on signale la nouvelle version.
use crate::app::Ctx;
use crate::util::*;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use tauri_plugin_updater::UpdaterExt;

const REPO: &str = "NOUSSS/precise-gunplay";
const CHECK_EVERY_MS: f64 = 2.0 * 60.0 * 60.0 * 1000.0;
const FIRST_CHECK_MS: f64 = 2000.0;
const LOG_MAX: u64 = 256 * 1024;

fn newer(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> { s.trim_start_matches('v').split('.').map(|x| x.parse().unwrap_or(0)).collect() };
    let (pa, pb) = (parse(a), parse(b));
    for i in 0..3 {
        let (x, y) = (pa.get(i).copied().unwrap_or(0), pb.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// Installée par l'installeur NSIS : il dépose sa désinstallation à côté de l'exécutable.
fn installed() -> bool {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("uninstall.exe").exists())).unwrap_or(false)
}

pub struct Updater {
    pub state: RefCell<Value>,
    portable: bool,
    dev: bool,
    log_file: PathBuf,
    /// Version de l'app (tauri.conf.json, reprise de package.json) : celle que compare l'updater.
    pub version: String,
    pending: RefCell<Option<(tauri_plugin_updater::Update, Vec<u8>)>>,
}

impl Updater {
    pub fn new(dir: &std::path::Path, version: String) -> Self {
        let dev = cfg!(debug_assertions);
        let portable = !dev && !installed();
        let up = Updater {
            state: RefCell::new(json!({ "current": version, "status": if dev { "dev" } else { "idle" }, "portable": portable })),
            portable,
            dev,
            log_file: dir.join("updater.log"),
            version,
            pending: RefCell::new(None),
        };
        if !dev && !portable {
            up.log("info", &format!("Démarrage v{}", up.version));
        }
        up
    }

    fn log(&self, level: &str, msg: &str) {
        if std::fs::metadata(&self.log_file).map(|m| m.len() > LOG_MAX).unwrap_or(false) {
            let _ = std::fs::rename(&self.log_file, self.log_file.with_extension("log.old"));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.log_file) {
            let _ = writeln!(f, "{} [{level}] {msg}", iso_now());
        }
    }
}

impl Ctx {
    fn update_set(&self, patch: Value) {
        let next = merge(&self.up.state.borrow(), &patch);
        *self.up.state.borrow_mut() = next.clone();
        self.emit("update", next);
    }

    pub fn updater_start(self: &Rc<Self>) {
        if self.up.dev {
            return;
        }
        let me = self.clone();
        tokio::task::spawn_local(async move {
            sleep(FIRST_CHECK_MS).await;
            loop {
                me.update_check().await;
                sleep(CHECK_EVERY_MS).await;
            }
        });
    }

    pub async fn update_check(self: &Rc<Self>) -> Value {
        if self.up.dev {
            return self.up.state.borrow().clone();
        }
        let status = self.up.state.borrow().at("status").s().to_string();
        if ["checking", "downloading", "ready"].contains(&status.as_str()) {
            return self.up.state.borrow().clone();
        }
        self.update_set(json!({ "status": "checking" }));
        if self.up.portable {
            self.check_portable().await;
            return self.up.state.borrow().clone();
        }
        let checked = match self.app.updater() {
            Ok(u) => u.check().await,
            Err(e) => Err(e),
        };
        match checked {
            Ok(Some(update)) => {
                let latest = update.version.clone();
                self.up.log("info", &format!("Nouvelle version {latest}"));
                self.update_set(json!({ "status": "downloading", "latest": latest, "progress": 0 }));
                let me = self.clone();
                tokio::task::spawn_local(async move {
                    let mut got = 0u64;
                    let mut shown = 0;
                    let r = update
                        .download(
                            |chunk, total| {
                                got += chunk as u64;
                                if let Some(t) = total.filter(|t| *t > 0) {
                                    let pct = (got * 100 / t) as i64;
                                    if pct != shown {
                                        shown = pct;
                                        me.update_set(json!({ "status": "downloading", "progress": pct }));
                                    }
                                }
                            },
                            || {},
                        )
                        .await;
                    match r {
                        Ok(bytes) => {
                            *me.up.pending.borrow_mut() = Some((update, bytes));
                            me.update_set(json!({ "status": "ready", "latest": latest, "retry": false }));
                        }
                        Err(e) => {
                            me.up.log("error", &e.to_string());
                            me.update_set(json!({ "status": "error", "error": e.to_string() }));
                        }
                    }
                });
            }
            Ok(None) => self.update_set(json!({ "status": "none" })),
            Err(e) => {
                self.up.log("error", &e.to_string());
                self.update_set(json!({ "status": "error", "error": e.to_string() }));
            }
        }
        self.up.state.borrow().clone()
    }

    async fn check_portable(&self) {
        let res = self
            .http
            .get(format!("https://api.github.com/repos/{REPO}/releases/latest"))
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", format!("PreciseGunplay/{}", self.up.version))
            .send()
            .await;
        let r: Res<String> = async {
            let res = res?;
            if !res.status().is_success() {
                return err(format!("GitHub {}", res.status().as_u16()));
            }
            Ok(res.json::<Value>().await?.at("tag_name").js_string())
        }
        .await;
        match r {
            Ok(tag) if newer(&tag, &self.up.version) => self.update_set(json!({ "status": "available", "latest": tag.trim_start_matches('v') })),
            Ok(_) => self.update_set(json!({ "status": "none" })),
            Err(e) => self.update_set(json!({ "status": "error", "error": e.msg })),
        }
    }

    /// Installation puis relance de l'app. Les fenêtres sont masquées tout de suite : le clic a un effet immédiat.
    pub fn update_install(&self) {
        let pending = self.up.pending.borrow_mut().take();
        match pending {
            Some((update, bytes)) => {
                self.up.log("info", &format!("Installation de la v{}", update.version));
                use tauri::Manager;
                if let Some(w) = self.app.get_webview_window("main") {
                    let _ = w.hide();
                }
                // Lance l'installeur puis ferme l'app (std::process::exit) : rien ne revient ici en cas de succès.
                if let Err(e) = update.install(&bytes) {
                    self.up.log("error", &e.to_string());
                    self.update_set(json!({ "status": "error", "error": e.to_string() }));
                }
            }
            None => crate::win::open_external(&format!("https://github.com/{REPO}/releases/latest")),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        assert!(super::newer("v1.23.0", "1.22.0"));
        assert!(!super::newer("1.22.0", "1.22.0"));
        assert!(!super::newer("1.9.9", "1.22.0"));
    }
}
