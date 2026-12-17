// Cœur de l'app : un seul fil pour toute la logique (comme le processus principal d'Electron), qui reçoit les
// appels de l'interface et lui renvoie ses événements.
use crate::assets::{Assets, VersionCache};
use crate::history::HistoryStore;
use crate::riot::{read_lockfile, RiotClient};
use crate::services::Services;
use crate::settings::{sanitize_patch, Settings};
use crate::stats::Stats;
use crate::stretch::Stretch;
use crate::updater::Updater;
use crate::util::*;
use crate::win;
use futures_util::future::{FutureExt, LocalBoxFuture, Shared};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;
use tauri::{AppHandle, Manager};
use tokio::sync::{mpsc, oneshot};

pub type SharedFut<T> = Shared<LocalBoxFuture<'static, T>>;

/// Lance la tâche tout de suite (comme une promesse) et la partage entre ceux qui l'attendent.
pub fn spawn_shared<T: Clone + 'static>(fut: impl Future<Output = T> + 'static) -> SharedFut<T> {
    let handle = tokio::task::spawn_local(fut);
    async move { handle.await.expect("tâche interrompue") }.boxed_local().shared()
}

const CLIENT_ACTIONS_MESSAGE: &str =
    "Fonction désactivée : elle agit directement sur votre compte via le Riot Client, ce que Riot peut sanctionner (suspension de compte).";
const NOT_CONNECTED: &str = "Compte non connecté. Lancez VALORANT et connectez-vous.";
// Vérifications sans réponse tolérées d'affilée avant de déclarer la connexion perdue (voir riot/watch.js).
const MISSED_CHECKS_MAX: u32 = 3;
// Résolution étirée : à la fermeture, l'écran revient en natif. Durée bornée : une tâche planifiée bloquée
// ne garde pas l'app en mémoire sans fenêtre.
const QUIT_CLEANUP_MS: f64 = 20000.0;

/// Canaux appelables sans compte connecté.
const NO_AUTH: &[&str] = &[
    "status", "connect", "assets", "assets-refresh", "restrictions", "settings-get", "settings-set", "launch-riot", "open-external",
    "update-state", "update-check", "update-install", "live-leave", "stretch-info", "stretch-install", "stretch-lock", "stretch-test",
    "stretch-check", "stretch-restore", "stretch-hotkeys-pause",
];

pub enum Msg {
    Call(String, Vec<Value>, oneshot::Sender<Value>),
    PageLoaded,
    Hotkey(String),
    /// Overlay : jeu au premier plan ou touche Tab changés.
    OverlayInput,
    /// Page de l'overlay chargée.
    OverlayLoaded,
    Quit,
}

static TX: OnceLock<mpsc::UnboundedSender<Msg>> = OnceLock::new();

pub fn send(msg: Msg) -> bool {
    TX.get().map(|tx| tx.send(msg).is_ok()).unwrap_or(false)
}

pub struct Ctx {
    pub app: AppHandle,
    pub data_dir: PathBuf,
    pub http: reqwest::Client,
    pub client: RiotClient,
    pub assets: Rc<Assets>,
    pub settings: Settings,
    pub sv: Services,
    pub st: Stats,
    pub up: Updater,
    pub stretch: Stretch,
    pub overlay: crate::overlay::Overlay,
    status: RefCell<Value>,
    connecting: Cell<bool>,
    checking: Cell<bool>,
    missed: Cell<u32>,
    cleaned_up: Cell<bool>,
}

/// Démarre le fil de la logique. Les appels de l'interface passent par `send`.
pub fn start(app: AppHandle, data_dir: PathBuf) {
    let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
    let _ = TX.set(tx);
    std::thread::Builder::new()
        .name("logique".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
            let local = tokio::task::LocalSet::new();
            local.block_on(&rt, async move {
                let ctx = Ctx::new(app, data_dir);
                ctx.boot();
                while let Some(msg) = rx.recv().await {
                    let ctx = ctx.clone();
                    match msg {
                        Msg::Call(ch, args, reply) => {
                            tokio::task::spawn_local(async move {
                                let _ = reply.send(ctx.dispatch(&ch, args).await);
                            });
                        }
                        Msg::PageLoaded => ctx.emit("status", ctx.status.borrow().clone()),
                        Msg::Hotkey(id) => ctx.stretch_hotkey(&id),
                        Msg::OverlayInput => ctx.overlay_input(),
                        Msg::OverlayLoaded => ctx.overlay_loaded(),
                        Msg::Quit => {
                            tokio::task::spawn_local(async move { ctx.quit().await });
                        }
                    }
                }
            });
        })
        .expect("fil de la logique");
}

impl Ctx {
    fn new(app: AppHandle, data_dir: PathBuf) -> Rc<Self> {
        let http = reqwest::Client::builder().build().expect("client HTTP");
        let version = VersionCache::new(http.clone());
        let assets = Assets::new(http.clone(), &data_dir, version.clone());
        let ctx = Rc::new(Ctx {
            client: RiotClient::new(version),
            assets,
            settings: Settings::new(&data_dir),
            sv: Services::default(),
            st: Stats::new(&data_dir),
            up: Updater::new(&data_dir, app.package_info().version.to_string()),
            stretch: Stretch::new(&data_dir),
            overlay: Default::default(),
            status: RefCell::new(json!({ "connected": false, "message": "Recherche du Riot Client…" })),
            connecting: Cell::new(false),
            checking: Cell::new(false),
            missed: Cell::new(0),
            cleaned_up: Cell::new(false),
            app,
            data_dir,
            http,
        });
        *ctx.sv.history_store.borrow_mut() = Some(HistoryStore::new(&ctx.data_dir));
        // Nouvelle version du jeu : données téléchargées après coup, l'interface prend la nouvelle liste.
        let weak = Rc::downgrade(&ctx);
        *ctx.assets.on_updated.borrow_mut() = Some(Box::new(move || {
            if let Some(me) = weak.upgrade() {
                if let Some(d) = me.assets.try_data() {
                    me.emit("assets", d.summary());
                }
            }
        }));
        ctx
    }

    fn boot(self: &Rc<Self>) {
        // Vérification des mises à jour programmée avant tout le reste du démarrage.
        self.updater_start();
        let me = self.clone();
        tokio::task::spawn_local(async move {
            loop {
                sleep(5.0 * 60.0 * 1000.0).await;
                me.stats_sync();
            }
        });
        let me = self.clone();
        tokio::task::spawn_local(async move { me.try_connect().await });
        self.watch_connection();
        self.stretch_start();
        self.overlay_start();
    }

    /// Événement vers l'interface (window.api.on).
    pub fn emit(&self, channel: &str, payload: Value) {
        if let Some(w) = self.app.get_webview_window("main") {
            let _ = w.eval(format!("window.__pg&&window.__pg({},{})", json!(channel), payload));
        }
    }

    fn set_status(&self, next: Value) {
        *self.status.borrow_mut() = next.clone();
        self.emit("status", next);
    }

    pub async fn try_connect(self: &Rc<Self>) {
        if self.connecting.get() {
            return;
        }
        self.connecting.set(true);
        let r = async {
            self.assets.load(false).await?;
            self.client.connect(&self.settings.region_override()).await
        }
        .await;
        match r {
            Ok(()) => {
                let puuid = self.client.puuid_s();
                let names = self.names(std::slice::from_ref(&puuid)).await;
                let mut st = json!({ "connected": true });
                if let Some((name, tag)) = names.get(&puuid) {
                    st["name"] = json!(name);
                    st["tag"] = json!(tag);
                }
                st["region"] = opt(self.client.region());
                st["puuid"] = json!(puuid);
                self.set_status(st);
                // Synchronise les matchs en arrière-plan une fois l'app chargée.
                let me = self.clone();
                tokio::task::spawn_local(async move {
                    sleep(8000.0).await;
                    me.stats_sync();
                });
            }
            Err(e) => {
                self.client.clear_tokens();
                let mut st = json!({ "connected": false, "message": e.msg });
                if let Some(c) = e.code {
                    st["code"] = json!(c);
                }
                self.set_status(st);
            }
        }
        self.connecting.set(false);
    }

    /// Même Riot Client qu'à la connexion : fichier de verrou présent, même port et même secret.
    fn lockfile_unchanged(&self) -> bool {
        match (read_lockfile(), self.client.lock()) {
            (Some(a), Some(b)) => a.port == b.port && a.password == b.password,
            _ => false,
        }
    }

    /// Vérifie que le Riot Client répond toujours et que c'est le même compte.
    async fn check_connection(self: &Rc<Self>) {
        if self.checking.get() {
            return;
        }
        self.checking.set(true);
        let previous = self.client.puuid();
        let tokens = self.client.tokens();
        let r = if !self.lockfile_unchanged() {
            Err(Error::code("RIOT_CLIENT_CLOSED", "Riot Client fermé. En attente…"))
        } else {
            self.client.refresh_tokens().await
        };
        match r {
            Ok(()) => {
                self.missed.set(0);
                if self.client.puuid() != previous {
                    self.client.reset();
                    let me = self.clone();
                    tokio::task::spawn_local(async move { me.try_connect().await });
                }
            }
            Err(e) => {
                // Pas de réponse, mais le même Riot Client est toujours annoncé par son fichier de verrou : on
                // garde les jetons (encore valables côté Riot) et on réessaie au tour suivant.
                let missed = self.missed.get() + 1;
                if e.code.as_deref() == Some("RIOT_CLIENT_CLOSED") && self.lockfile_unchanged() && missed < MISSED_CHECKS_MAX {
                    self.missed.set(missed);
                    self.client.set_tokens(tokens);
                } else {
                    self.missed.set(0);
                    self.client.reset();
                    let msg = if e.msg.is_empty() { "Riot Client fermé. En attente…".to_string() } else { e.msg };
                    let mut st = json!({ "connected": false, "message": msg });
                    if let Some(c) = e.code {
                        st["code"] = json!(c);
                    }
                    self.set_status(st);
                }
            }
        }
        self.checking.set(false);
    }

    fn watch_connection(self: &Rc<Self>) {
        let me = self.clone();
        tokio::task::spawn_local(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tick.tick().await;
                if me.connecting.get() {
                    continue;
                }
                let m = me.clone();
                if !me.client.connected() {
                    tokio::task::spawn_local(async move { m.try_connect().await });
                } else {
                    tokio::task::spawn_local(async move { m.check_connection().await });
                }
            }
        });
    }

    fn with_login_item(&self, mut v: Value) -> Value {
        v["openAtLogin"] = json!(win::login_item_enabled());
        v
    }

    async fn dispatch(self: &Rc<Self>, ch: &str, args: Vec<Value>) -> Value {
        match self.handle(ch, &args).await {
            Ok(data) => json!({ "ok": true, "data": data }),
            Err(e) => {
                let mut o = json!({ "ok": false, "error": e.msg });
                if let Some(c) = e.code {
                    o["code"] = json!(c);
                }
                o
            }
        }
    }

    async fn handle(self: &Rc<Self>, ch: &str, args: &[Value]) -> Res<Value> {
        if !NO_AUTH.contains(&ch) && !self.client.connected() {
            return err(NOT_CONNECTED);
        }
        let a = |i: usize| args.get(i).unwrap_or(&NULL);
        let queue = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
        let disabled = || Err(Error::code("CLIENT_ACTIONS_DISABLED", CLIENT_ACTIONS_MESSAGE));
        let px0 = || if self.settings.px0() { Ok(()) } else { err("Liste de souhaits PX-0 non liée.") };
        match ch {
            "status" => Ok(self.status.borrow().clone()),
            "connect" => {
                self.try_connect().await;
                Ok(self.status.borrow().clone())
            }
            "assets" | "assets-refresh" => {
                self.assets.load(ch == "assets-refresh").await?;
                Ok(self.assets.data().summary())
            }
            "restrictions" => Ok(json!({ "clientActions": false, "message": CLIENT_ACTIONS_MESSAGE })),
            "settings-get" => Ok(self.with_login_item(self.settings.get())),
            "settings-set" => {
                let patch = sanitize_patch(a(0))?; // « Réglage invalide. » sur toute clé ou valeur inattendue
                let before = self.settings.get().at("regionOverride").clone();
                let mut rest = patch.clone();
                if let Some(o) = rest.as_object_mut() {
                    o.remove("openAtLogin");
                }
                if let Some(open) = patch.at("openAtLogin").as_bool() {
                    win::set_login_item(open);
                }
                let next = self.with_login_item(self.settings.update(&rest));
                if patch.as_object().map(|o| o.contains_key("regionOverride")).unwrap_or(false) && *patch.at("regionOverride") != before {
                    self.client.reset();
                    let me = self.clone();
                    tokio::task::spawn_local(async move { me.try_connect().await });
                }
                if patch.at("stretch").truthy() {
                    self.stretch_configure();
                }
                Ok(next)
            }
            "launch-riot" => win::launch_riot().map(|_| json!(true)),
            "open-external" => {
                win::open_external(&a(0).js_string());
                Ok(Value::Null)
            }
            "update-state" => Ok(self.up.state.borrow().clone()),
            "update-check" => Ok(self.update_check().await),
            "update-install" => {
                // L'installeur ferme l'app : écrans et résolution sont remis en place avant de le lancer.
                if self.up.state.borrow().at("status").s() == "ready" && !self.cleaned_up.get() && self.stretch_needs_cleanup() {
                    self.cleaned_up.set(true);
                    self.cleanup_before_quit().await;
                }
                self.update_install();
                Ok(Value::Null)
            }

            "profile" => self.profile().await,
            "store" => self.store().await,
            "collection" => self.collection().await,
            "live" => self.live().await,
            "live-leave" => {
                self.live_left();
                Ok(Value::Null)
            }
            "history" => self.history(queue(a(0))).await,
            "history-cached" => Ok(self.history_cached(queue(a(0)))),
            "party" => self.party().await,
            "friends" => self.friends().await,
            "chat-unread" => self.chat_unread().await,
            "chat-messages" => self.chat_messages(&a(0).js_string()).await,
            "chat-read" | "chat-send" | "party-queue" | "party-matchmaking" | "party-access" => disabled(),
            // Liste de souhaits PX-0 : rien ne part vers PX-0 tant que la liaison n'est pas activée.
            "wishlist" => {
                px0()?;
                self.wishlist("GET", None).await
            }
            "wishlist-add" => {
                px0()?;
                self.wishlist("PUT", Some(a(0))).await
            }
            "wishlist-remove" => {
                px0()?;
                self.wishlist("DELETE", Some(a(0))).await
            }
            "px0-link-start" => {
                px0()?;
                self.px0_link_start().await
            }
            "px0-link" => {
                px0()?;
                self.px0_link(a(0), false).await
            }
            "px0-link-qr" => {
                px0()?;
                self.px0_link(a(0), true).await
            }
            "wishlist-catalog" => self.wishlist_catalog().await,
            "stats-data" => self.stats_data().await,
            "stats-sync" => {
                self.stats_sync();
                Ok(self.st.state.borrow().clone())
            }

            "stretch-info" => self.stretch_info().await,
            "stretch-install" => self.stretch_install_monitors().await,
            "stretch-lock" => self.stretch_set_game_config_lock(a(0).truthy()).await,
            "stretch-test" => self.stretch_test().await,
            "stretch-check" => {
                let ok = |v: &Value| v.as_f64().map(|x| x.fract() == 0.0 && (640.0..=7680.0).contains(&x)).unwrap_or(false);
                if !ok(a(0)) || !ok(a(1)) {
                    return err("Résolution invalide.");
                }
                self.stretch_check_mode(a(0).n() as i32, a(1).n() as i32).await
            }
            "stretch-restore" => self.stretch_restore_all().await,
            "stretch-hotkeys-pause" => {
                self.stretch_pause_hotkeys(a(0).truthy());
                Ok(Value::Null)
            }
            _ => err(format!("No handler registered for '{ch}'")),
        }
    }

    async fn cleanup_before_quit(self: &Rc<Self>) {
        tokio::select! {
            _ = self.stretch_shutdown() => {},
            _ = sleep(QUIT_CLEANUP_MS) => {},
        }
    }

    /// Fermeture de l'app : écran remis en natif et écrans réactivés avant de quitter.
    async fn quit(self: &Rc<Self>) {
        if !self.cleaned_up.get() && self.stretch_needs_cleanup() {
            self.cleaned_up.set(true);
            self.cleanup_before_quit().await;
        }
        crate::QUITTING.store(true, std::sync::atomic::Ordering::SeqCst);
        self.app.exit(0);
    }
}
