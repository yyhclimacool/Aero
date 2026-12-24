use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use aero_core::{FtsQuery, Workspace, WorkspacePath};
use aero_index::SearchHit;
use gpui_kit::{App, AppContext as _, Context, Task};
use serde::{Deserialize, Serialize};

use crate::semantic_policy::{INDEX_BATCH, MODEL_IDLE_RELEASE, may_index, rest_after_batch};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct RemoteSearch {
    pub endpoint: String,
    pub model: String,
    pub key_env: String,
    pub dimension: usize,
    pub allow_uploads: bool,
    pub workspace: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct SearchPreferences {
    pub semantic_enabled: bool,
    pub allow_model_downloads: bool,
    pub indexing_paused: bool,
    pub remote: Option<RemoteSearch>,
}

impl Default for RemoteSearch {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            model: String::new(),
            key_env: String::new(),
            dimension: aero_embedding::DIMENSION,
            allow_uploads: false,
            workspace: String::new(),
        }
    }
}

impl RemoteSearch {
    pub(crate) fn validate(&self) -> Result<String, String> {
        if self.key_env.len() > 128
            || self.key_env.bytes().any(|byte| !byte.is_ascii_alphanumeric() && byte != b'_')
        {
            return Err("凭据只能配置环境变量名称，不能填写 API 密钥".into());
        }
        aero_embedding::RemoteEmbedder::cache_id_for_dimension(&self.endpoint, &self.model, self.dimension)
    }
}

fn configured_model(preferences: &SearchPreferences) -> Result<String, String> {
    let Some(remote) = &preferences.remote else { return Ok(aero_embedding::MODEL_ID.into()) };
    if !remote.allow_uploads {
        return Err("尚未允许上传笔记片段与查询；全文搜索仍可用".into());
    }
    remote.validate()
}

impl SearchPreferences {
    pub(crate) fn load(data_dir: &Path) -> Self {
        std::fs::read_to_string(data_dir.join("search.toml"))
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelStatus {
    Missing,
    Downloading { downloaded: u64, total: u64 },
    Loading,
    Ready,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SemanticPhase {
    Disabled,
    WaitingForModel,
    Paused,
    WaitingForIdle,
    Indexing { done: usize, total: usize },
    Ready { notes: usize, chunks: usize },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticStatus {
    pub model: ModelStatus,
    pub phase: SemanticPhase,
    pub revision: u64,
    pub scope_revision: u64,
}

impl Default for SemanticStatus {
    fn default() -> Self {
        Self { model: ModelStatus::Missing, phase: SemanticPhase::Disabled, revision: 0, scope_revision: 0 }
    }
}

type Reply = Arc<Mutex<Option<Result<Vec<SearchHit>, String>>>>;

struct Query {
    text: String,
    limit: usize,
    reply: Reply,
    cancelled: Arc<AtomicBool>,
}

struct Control {
    preferences: SearchPreferences,
    save_preferences: bool,
    download: bool,
    rescan: bool,
    changed: BTreeSet<WorkspacePath>,
    query: Option<Query>,
}

struct Shared {
    control: Mutex<Control>,
    status: Mutex<SemanticStatus>,
    wake: Condvar,
    stopped: AtomicBool,
    download_cancelled: AtomicBool,
    activity: AtomicU64,
}

fn now_millis() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

impl Shared {
    fn phase(&self, phase: SemanticPhase) {
        self.status.lock().unwrap().phase = phase;
    }

    fn model(&self, model: ModelStatus) {
        self.status.lock().unwrap().model = model;
    }

    fn index_interrupted(&self, path: Option<&WorkspacePath>) -> bool {
        let control = self.control.lock().unwrap();
        let idle = Duration::from_millis(now_millis().saturating_sub(self.activity.load(Ordering::Acquire)));
        self.stopped.load(Ordering::Acquire)
            || !control.preferences.semantic_enabled
            || control.rescan
            || path.is_some_and(|path| control.changed.contains(path))
            || !may_index(idle, control.preferences.indexing_paused, control.query.is_some())
    }

    fn wait(&self, duration: Duration) {
        let guard = self.control.lock().unwrap();
        if self.stopped.load(Ordering::Acquire)
            || guard.query.is_some()
            || guard.save_preferences
            || guard.download
        {
            return;
        }
        let _ = self.wake.wait_timeout(guard, duration).unwrap();
    }
}

pub struct SemanticService {
    workspace_id: String,
    preferences: SearchPreferences,
    shared: Arc<Shared>,
    thread: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    close_lock: Arc<Mutex<()>>,
    poll: Option<Task<()>>,
}

pub(crate) struct SemanticShutdown {
    shared: Arc<Shared>,
    thread: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    lock: Arc<Mutex<()>>,
}

impl Drop for SemanticShutdown {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.download_cancelled.store(true, Ordering::Release);
        self.shared.wake.notify_all();
        let _closing = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(thread) = self.thread.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = thread.join();
        }
    }
}

impl SemanticService {
    pub fn new(workspace: Arc<Workspace>, data_dir: PathBuf, cx: &mut Context<Self>) -> Self {
        let workspace_id = workspace.id().to_owned();
        let mut preferences = SearchPreferences::load(&data_dir);
        if let Some(remote) = &mut preferences.remote
            && remote.workspace != workspace_id
        {
            remote.allow_uploads = false;
        }
        let shared = Arc::new(Shared {
            control: Mutex::new(Control {
                preferences: preferences.clone(),
                save_preferences: false,
                download: false,
                rescan: true,
                changed: BTreeSet::new(),
                query: None,
            }),
            status: Mutex::new(SemanticStatus::default()),
            wake: Condvar::new(),
            stopped: AtomicBool::new(false),
            download_cancelled: AtomicBool::new(false),
            activity: AtomicU64::new(now_millis()),
        });
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("aero-semantic".into())
            .spawn(move || worker_loop(workspace, data_dir, worker));
        let thread = match thread {
            Ok(thread) => Some(thread),
            Err(error) => {
                shared.phase(SemanticPhase::Failed(error.to_string()));
                None
            }
        };
        let mut this = Self {
            workspace_id,
            preferences,
            shared,
            thread: Arc::new(Mutex::new(thread)),
            close_lock: Arc::default(),
            poll: None,
        };
        this.start_poll(cx);
        this
    }

    pub(crate) fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    pub fn preferences(&self) -> &SearchPreferences {
        &self.preferences
    }

    pub fn status(&self) -> SemanticStatus {
        self.shared.status.lock().unwrap().clone()
    }

    fn start_poll(&mut self, cx: &mut Context<Self>) {
        self.poll = Some(cx.spawn(async move |this, cx| {
            let mut previous = None;
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let Ok(done) = this.update(cx, |this, cx| {
                    let status = this.status();
                    if previous.as_ref() != Some(&status) {
                        previous = Some(status.clone());
                        cx.notify();
                    }
                    this.shared.stopped.load(Ordering::Acquire)
                        || (!this.preferences.semantic_enabled
                            && !matches!(status.model, ModelStatus::Downloading { .. }))
                }) else {
                    return;
                };
                if done {
                    return;
                }
            }
        }));
    }

    pub fn set_preferences(&mut self, mut preferences: SearchPreferences, cx: &mut Context<Self>) {
        if let Some(remote) = &mut preferences.remote
            && remote.workspace != self.workspace_id
        {
            remote.allow_uploads = false;
        }
        if self.preferences == preferences {
            return;
        }
        if !preferences.allow_model_downloads {
            self.shared.download_cancelled.store(true, Ordering::Release);
        }
        {
            let mut control = self.shared.control.lock().unwrap();
            if (preferences.semantic_enabled && !control.preferences.semantic_enabled)
                || preferences.remote != control.preferences.remote
            {
                control.rescan = true;
            }
            control.preferences = preferences.clone();
            control.save_preferences = true;
        }
        self.preferences = preferences;
        self.shared.wake.notify_all();
        self.start_poll(cx);
        cx.notify();
    }

    pub fn download_model(&mut self, cx: &mut Context<Self>) {
        if !self.preferences.allow_model_downloads {
            self.shared.model(ModelStatus::Failed("尚未允许下载模型；笔记与查询不会发送到网络".into()));
            cx.notify();
            return;
        }
        if matches!(self.status().model, ModelStatus::Downloading { .. }) {
            return;
        }
        self.shared.download_cancelled.store(false, Ordering::Release);
        self.shared.control.lock().unwrap().download = true;
        self.shared.model(ModelStatus::Downloading { downloaded: 0, total: aero_embedding::DOWNLOAD_BYTES });
        self.shared.wake.notify_all();
        self.start_poll(cx);
        cx.notify();
    }

    pub fn cancel_download(&mut self, cx: &mut Context<Self>) {
        self.shared.download_cancelled.store(true, Ordering::Release);
        self.shared.control.lock().unwrap().download = false;
        self.shared.wake.notify_all();
        cx.notify();
    }

    pub fn touch_activity(&self) {
        self.shared.activity.store(now_millis(), Ordering::Release);
    }

    pub fn note_changed(&mut self, paths: Vec<WorkspacePath>, cx: &mut Context<Self>) {
        self.shared.control.lock().unwrap().changed.extend(paths.into_iter().filter(|p| {
            p.is_note()
                && !p.parent().split('/').any(|part| part.starts_with('.') || part.ends_with(".assets"))
        }));
        self.shared.wake.notify_all();
        if self.preferences.semantic_enabled {
            self.start_poll(cx);
        }
    }

    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        self.shared.control.lock().unwrap().rescan = true;
        self.shared.wake.notify_all();
        if self.preferences.semantic_enabled {
            self.start_poll(cx);
        }
    }

    pub fn query(&self, text: String, limit: usize, cx: &App) -> Task<Result<Vec<SearchHit>, String>> {
        self.touch_activity();
        if !self.preferences.semantic_enabled {
            return Task::ready(Err("语义检索未启用".into()));
        }
        if !matches!(self.status().model, ModelStatus::Ready | ModelStatus::Loading) {
            return Task::ready(Err("本地模型尚未就绪，全文结果仍可用".into()));
        }
        let reply = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let query =
            Query { text, limit: limit.clamp(1, 200), reply: reply.clone(), cancelled: cancelled.clone() };
        if let Some(old) = self.shared.control.lock().unwrap().query.replace(query) {
            old.cancelled.store(true, Ordering::Release);
            *old.reply.lock().unwrap() = Some(Err("查询已被更新".into()));
        }
        self.shared.wake.notify_all();
        let shared = self.shared.clone();
        let executor = cx.background_executor().clone();
        let cancellation = CancelQuery(cancelled);
        cx.background_spawn(async move {
            let _cancel = cancellation;
            loop {
                if let Some(result) = reply.lock().unwrap().take() {
                    return result;
                }
                if shared.stopped.load(Ordering::Acquire) {
                    return Err("Workspace 已关闭".into());
                }
                // A native worker cannot wake GPUI's deterministic test executor directly.
                executor.timer(Duration::from_millis(20)).await;
            }
        })
    }

    /// Completion includes the worker, downloader and native index/model destruction.
    /// The owner must await this before dropping the service or quitting/reopening.
    pub fn close_async(&self, cx: &App) -> Task<()> {
        self.request_stop();
        let guard = self.shutdown_guard();
        cx.background_spawn(async move { drop(guard) })
    }

    fn request_stop(&self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.download_cancelled.store(true, Ordering::Release);
        self.shared.wake.notify_all();
    }

    pub(crate) fn shutdown_guard(&self) -> SemanticShutdown {
        SemanticShutdown {
            shared: self.shared.clone(),
            thread: self.thread.clone(),
            lock: self.close_lock.clone(),
        }
    }

    pub fn close_blocking(&self) {
        drop(self.shutdown_guard());
    }
}

impl Drop for SemanticService {
    fn drop(&mut self) {
        self.close_blocking();
    }
}

struct CancelQuery(Arc<AtomicBool>);
impl Drop for CancelQuery {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn save_preferences(dir: &Path, preferences: &SearchPreferences) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let text = toml::to_string(preferences).map_err(|error| error.to_string())?;
    let pending = dir.join(format!(".search-{}.tmp", std::process::id()));
    std::fs::write(&pending, text).map_err(|error| error.to_string())?;
    std::fs::rename(pending, dir.join("search.toml")).map_err(|error| error.to_string())
}

struct IndexJob {
    plan: aero_index::semantic::SemanticPlan,
    vectors: Vec<Vec<f32>>,
}

enum Engine {
    Local(Box<aero_embedding::LocalEmbedder>),
    Remote(aero_embedding::RemoteEmbedder),
}

impl Engine {
    fn embed(&mut self, texts: &[String], query: bool) -> Result<Vec<Vec<f32>>, String> {
        match self {
            Self::Local(model) => model.embed(texts, query),
            Self::Remote(model) => model.embed(texts),
        }
    }
}

fn load_model(
    engine: &mut Option<Engine>,
    root: &Path,
    preferences: &SearchPreferences,
    shared: &Shared,
) -> Result<(), String> {
    if engine.is_none() {
        configured_model(preferences)?;
        shared.model(ModelStatus::Loading);
        let result = if let Some(remote) = &preferences.remote {
            let key = if remote.key_env.is_empty() {
                Ok(None)
            } else {
                std::env::var(&remote.key_env)
                    .map(Some)
                    .map_err(|_| "指定的 API 凭据环境变量未设置".to_owned())
            };
            key.and_then(|key| {
                aero_embedding::RemoteEmbedder::with_dimension(
                    &remote.endpoint,
                    &remote.model,
                    key.as_deref(),
                    remote.dimension,
                )
            })
            .map(Engine::Remote)
        } else {
            aero_embedding::LocalEmbedder::load(root).map(|model| Engine::Local(Box::new(model)))
        };
        match result {
            Ok(model) => *engine = Some(model),
            Err(error) => {
                shared.model(ModelStatus::Failed(error.clone()));
                return Err(error);
            }
        }
        shared.model(ModelStatus::Ready);
    }
    Ok(())
}

fn worker_loop(workspace: Arc<Workspace>, data_dir: PathBuf, shared: Arc<Shared>) {
    let models = data_dir.join("models");
    let mut available = aero_embedding::model_available(&models);
    shared.model(if available { ModelStatus::Ready } else { ModelStatus::Missing });
    let mut engine = None;
    let mut index: Option<aero_index::semantic::SemanticIndex> = None;
    let mut downloader: Option<std::thread::JoinHandle<()>> = None;
    let mut pending = VecDeque::new();
    let mut queued = BTreeSet::new();
    let mut live_paths = HashSet::new();
    let mut current: Option<IndexJob> = None;
    let mut needs_rescan = true;
    let mut completed = 0;
    let mut total = 0;
    let mut last_model_use = Instant::now();
    let mut rest_until = Instant::now();
    let mut model_id = aero_embedding::MODEL_ID.to_owned();
    let mut failures = BTreeMap::<WorkspacePath, String>::new();
    let mut writes = 0usize;
    loop {
        if shared.stopped.load(Ordering::Acquire) {
            break;
        }
        if downloader.as_ref().is_some_and(|task| task.is_finished()) {
            let _ = downloader.take().unwrap().join();
            available = aero_embedding::model_available(&models);
            needs_rescan = true;
        }
        let (preferences, save, start_download, rescan, changed, query) = {
            let mut control = shared.control.lock().unwrap();
            (
                control.preferences.clone(),
                std::mem::take(&mut control.save_preferences),
                std::mem::take(&mut control.download),
                std::mem::take(&mut control.rescan),
                std::mem::take(&mut control.changed),
                control.query.take(),
            )
        };
        if save {
            if let Err(error) = save_preferences(&data_dir, &preferences) {
                shared.phase(SemanticPhase::Failed(format!("设置保存失败：{error}")));
            }
            if downloader.is_none() {
                available = aero_embedding::model_available(&models);
                shared.model(if available { ModelStatus::Ready } else { ModelStatus::Missing });
            }
        }
        if start_download
            && preferences.remote.is_none()
            && preferences.allow_model_downloads
            && downloader.is_none()
        {
            if available {
                shared.model(ModelStatus::Ready);
            } else {
                let root = models.clone();
                let state = shared.clone();
                match std::thread::Builder::new().name("aero-model-download".into()).spawn(move || {
                    let result = aero_embedding::download_model(
                        &root,
                        &state.download_cancelled,
                        |downloaded, total| {
                            state.model(ModelStatus::Downloading { downloaded, total });
                        },
                    );
                    state.model(match result {
                        Ok(()) => ModelStatus::Ready,
                        Err(_) if state.download_cancelled.load(Ordering::Acquire) => ModelStatus::Missing,
                        Err(error) => ModelStatus::Failed(error),
                    });
                    state.wake.notify_all();
                }) {
                    Ok(task) => downloader = Some(task),
                    Err(error) => shared.model(ModelStatus::Failed(error.to_string())),
                }
            }
        }
        let configuration = configured_model(&preferences);
        let desired = configuration.as_ref().cloned().unwrap_or_else(|_| "remote-disabled".into());
        let changed_model = model_id != desired;
        if changed_model {
            model_id = desired;
            engine = None;
            index = None;
            current = None;
            pending.clear();
            queued.clear();
            failures.clear();
            completed = 0;
            total = 0;
            needs_rescan = true;
            shared.status.lock().unwrap().scope_revision += 1;
        }
        let ready = if preferences.remote.is_some() {
            if changed_model || configuration.is_err() {
                shared.model(match &configuration {
                    Ok(_) => ModelStatus::Ready,
                    Err(error) => ModelStatus::Failed(error.clone()),
                });
            }
            configuration.is_ok()
        } else {
            if changed_model {
                shared.model(if available { ModelStatus::Ready } else { ModelStatus::Missing });
            }
            available
        };
        needs_rescan |= rescan || changed.iter().any(|path| !live_paths.contains(path));
        if rescan {
            current = None;
            if preferences.remote.is_some() {
                engine = None;
            }
        }
        for path in changed {
            failures.remove(&path);
            let replaces_current = current.as_ref().is_some_and(|job| job.plan.path == path);
            if replaces_current {
                current = None;
            }
            if queued.insert(path.clone()) {
                pending.push_back(path);
                if !replaces_current {
                    total += 1;
                }
            }
        }
        if !preferences.semantic_enabled || !ready {
            if let Some(query) = query {
                *query.reply.lock().unwrap() = Some(Err(configuration
                    .err()
                    .unwrap_or_else(|| "语义模型未启用或未就绪；全文结果仍可用".into())));
            }
            engine = None;
            if !preferences.semantic_enabled {
                index = None;
                current = None;
                pending.clear();
                queued.clear();
                failures.clear();
                completed = 0;
                total = 0;
                needs_rescan = true;
                shared.phase(SemanticPhase::Disabled);
            } else {
                shared.phase(SemanticPhase::WaitingForModel);
            }
            shared.wait(Duration::from_millis(250));
            continue;
        }
        if index.is_none() {
            if query.is_none() && preferences.indexing_paused {
                shared.phase(SemanticPhase::Paused);
                shared.wait(Duration::from_millis(100));
                continue;
            }
            match aero_index::semantic::SemanticIndex::open_interruptible(
                workspace.clone(),
                &data_dir.join("index"),
                &model_id,
                preferences.remote.as_ref().map_or(aero_embedding::DIMENSION, |remote| remote.dimension),
                false,
                || {
                    shared.stopped.load(Ordering::Acquire)
                        || !shared.control.lock().unwrap().preferences.semantic_enabled
                        || query.as_ref().is_some_and(|q| q.cancelled.load(Ordering::Acquire))
                },
            ) {
                Ok(Some(opened)) => {
                    index = Some(opened);
                    writes = 1;
                }
                Ok(None) => {
                    if let Some(query) = query {
                        *query.reply.lock().unwrap() = Some(Err("查询已取消".into()));
                    }
                    continue;
                }
                Err(error) => {
                    if let Some(query) = query {
                        *query.reply.lock().unwrap() = Some(Err(error.clone()));
                    }
                    shared.phase(SemanticPhase::Failed(error));
                    shared.wait(Duration::from_secs(2));
                    continue;
                }
            }
        }
        if needs_rescan {
            let started = Instant::now();
            let scan = workspace
                .notes()
                .map_err(|e| e.to_string())
                .and_then(|paths| Ok((paths, index.as_ref().unwrap().known_paths()?)));
            match scan {
                Ok((paths, known)) => {
                    let next_live = paths.iter().cloned().collect();
                    if live_paths != next_live {
                        shared.status.lock().unwrap().scope_revision += 1;
                    }
                    live_paths = next_live;
                    index.as_mut().unwrap().set_live_paths(live_paths.clone());
                    for path in paths.into_iter().chain(known.into_iter().filter(|p| !live_paths.contains(p)))
                    {
                        if queued.insert(path.clone()) {
                            pending.push_back(path);
                        }
                    }
                    completed = 0;
                    total = pending.len() + usize::from(current.is_some());
                    needs_rescan = false;
                    rest_until = Instant::now() + rest_after_batch(started.elapsed());
                }
                Err(error) => {
                    if let Some(query) = query {
                        *query.reply.lock().unwrap() = Some(Err(error.clone()));
                    }
                    shared.phase(SemanticPhase::Failed(error));
                    shared.wait(Duration::from_secs(2));
                    continue;
                }
            }
        }
        if let Some(query) = query {
            let cancelled = || {
                let control = shared.control.lock().unwrap();
                shared.stopped.load(Ordering::Acquire)
                    || query.cancelled.load(Ordering::Acquire)
                    || !control.preferences.semantic_enabled
                    || control.query.is_some()
                    || control.rescan
            };
            if !cancelled() {
                let mut parsed = FtsQuery::parse(&query.text);
                parsed.limit = query.limit;
                let result = if parsed.text.is_empty() || index.as_ref().unwrap().stats().1 == 0 {
                    Ok(Vec::new())
                } else {
                    load_model(&mut engine, &models, &preferences, &shared).and_then(|()| {
                        if cancelled() {
                            return Err("查询已取消".into());
                        }
                        last_model_use = Instant::now();
                        let vectors = engine.as_mut().unwrap().embed(&[parsed.text.clone()], true)?;
                        if cancelled() {
                            return Err("查询已取消".into());
                        }
                        index.as_ref().unwrap().search_interruptible(&vectors[0], &parsed, cancelled)
                    })
                };
                *query.reply.lock().unwrap() = Some(result);
            } else {
                *query.reply.lock().unwrap() = Some(Err("查询已取消".into()));
            }
            continue;
        }
        let idle =
            Duration::from_millis(now_millis().saturating_sub(shared.activity.load(Ordering::Acquire)));
        let query_pending = shared.control.lock().unwrap().query.is_some();
        if !may_index(idle, preferences.indexing_paused, query_pending) || Instant::now() < rest_until {
            shared.phase(if preferences.indexing_paused {
                SemanticPhase::Paused
            } else {
                SemanticPhase::WaitingForIdle
            });
            if engine.is_some() && last_model_use.elapsed() >= MODEL_IDLE_RELEASE {
                engine = None;
            }
            shared.wait(Duration::from_millis(100));
            continue;
        }
        let started = Instant::now();
        if current.is_none()
            && let Some(path) = pending.pop_front()
        {
            queued.remove(&path);
            let before = index.as_ref().unwrap().stats();
            let cancelled = std::cell::Cell::new(false);
            let prepared = index.as_mut().unwrap().prepare_note_interruptible(&path, || {
                cancelled.set(cancelled.get() || shared.index_interrupted(Some(&path)));
                cancelled.get()
            });
            if index.as_ref().unwrap().stats() != before {
                shared.status.lock().unwrap().revision += 1;
            }
            match prepared {
                Ok(Some(plan)) => {
                    current = Some(IndexJob { vectors: Vec::with_capacity(plan.chunks.len()), plan })
                }
                Ok(None) if cancelled.get() => {
                    if queued.insert(path.clone()) {
                        pending.push_front(path);
                    }
                    continue;
                }
                Ok(None) => {
                    completed += 1;
                    failures.remove(&path);
                }
                Err(error) => {
                    completed += 1;
                    failures.insert(path, error);
                }
            }
        }
        if let Some(job) = current.as_mut() {
            shared.phase(SemanticPhase::Indexing { done: completed, total: total.max(completed + 1) });
            let start = job.vectors.len();
            let end = (start + INDEX_BATCH).min(job.plan.chunks.len());
            let texts: Vec<_> = job.plan.chunks[start..end].iter().map(|chunk| chunk.text.clone()).collect();
            if shared.index_interrupted(Some(&job.plan.path)) {
                continue;
            }
            let result = if texts.is_empty() {
                Ok(Vec::new())
            } else {
                load_model(&mut engine, &models, &preferences, &shared).and_then(|()| {
                    if shared.index_interrupted(Some(&job.plan.path)) {
                        return Ok(Vec::new());
                    }
                    last_model_use = Instant::now();
                    engine.as_mut().unwrap().embed(&texts, false)
                })
            };
            match result {
                Ok(vectors) => {
                    job.vectors.extend(vectors);
                    if job.vectors.len() == job.plan.chunks.len() {
                        match index.as_mut().unwrap().commit_note_interruptible(
                            &job.plan,
                            &job.vectors,
                            || shared.index_interrupted(Some(&job.plan.path)),
                        ) {
                            Ok(true) => {
                                shared.status.lock().unwrap().revision += 1;
                                failures.remove(&job.plan.path);
                                writes += 1;
                            }
                            Ok(false) if shared.index_interrupted(Some(&job.plan.path)) => continue,
                            Ok(false) => {
                                if queued.insert(job.plan.path.clone()) {
                                    pending.push_back(job.plan.path.clone());
                                    total += 1;
                                }
                            }
                            Err(error) => {
                                failures.insert(job.plan.path.clone(), error);
                            }
                        }
                        current = None;
                        completed += 1;
                    }
                }
                Err(error) => {
                    failures.insert(job.plan.path.clone(), error.clone());
                    shared.model(ModelStatus::Failed(error));
                    available = false;
                    current = None;
                    completed += 1;
                }
            }
            rest_until = Instant::now() + rest_after_batch(started.elapsed());
        } else if pending.is_empty() {
            if writes > 0 {
                match index.as_mut().unwrap().flush_interruptible(|| shared.index_interrupted(None)) {
                    Ok(true) => writes = 0,
                    Ok(false) => continue,
                    Err(error) => {
                        shared.phase(SemanticPhase::Failed(error));
                        shared.wait(Duration::from_secs(2));
                        continue;
                    }
                }
            }
            let (notes, chunks) = index.as_ref().unwrap().stats();
            shared.phase(match failures.iter().next() {
                Some((path, error)) => SemanticPhase::Failed(format!(
                    "已索引 {notes} 篇；{} 篇暂未完成（{path}：{error}），全文仍可用",
                    failures.len()
                )),
                None => SemanticPhase::Ready { notes, chunks },
            });
            if engine.is_some() && last_model_use.elapsed() >= MODEL_IDLE_RELEASE {
                engine = None;
            }
            shared.wait(Duration::from_millis(250));
        } else {
            if writes >= 32 {
                match index.as_mut().unwrap().flush_interruptible(|| shared.index_interrupted(None)) {
                    Ok(true) => writes = 0,
                    Ok(false) => continue,
                    Err(error) => {
                        shared.phase(SemanticPhase::Failed(error));
                        shared.wait(Duration::from_secs(2));
                        continue;
                    }
                }
            }
            rest_until = Instant::now() + rest_after_batch(started.elapsed());
        }
    }
    shared.download_cancelled.store(true, Ordering::Release);
    let control = shared.control.lock().unwrap();
    if control.save_preferences
        && let Err(error) = save_preferences(&data_dir, &control.preferences)
    {
        log::error!("search settings save on close: {error}");
        shared.phase(SemanticPhase::Failed(format!("设置保存失败：{error}")));
    }
    drop(control);
    if let Some(downloader) = downloader {
        let _ = downloader.join();
    }
    // Committed notes are already durable; leave interrupted cleanup journaled for reopen.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn model_download_progress_bar_follows_the_service_state(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{AppContext as _, Context, Entity, IntoElement, Render, Window};

        struct Preview {
            service: Entity<SemanticService>,
            settings: Entity<crate::search_settings::SearchSettings>,
        }

        impl Render for Preview {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.settings.clone()
            }
        }

        cx.update(gpui_kit::init);
        let notes = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let workspace = Arc::new(Workspace::open(notes.path()).unwrap());
        let (preview, _) = cx.add_window_view(|window, cx| {
            let service = cx.new(|cx| SemanticService::new(workspace, data.path().into(), cx));
            service.update(cx, |service, _| service.close_blocking());
            let settings = crate::search_settings::view(service.clone(), window, cx);
            Preview { service, settings }
        });
        let cx = &mut gpui_kit::VisualTestContext::from_window(cx.windows()[0], cx);
        for (model, visible) in [
            (ModelStatus::Missing, false),
            (ModelStatus::Downloading { downloaded: 85_762_243, total: 135_137_323 }, true),
            (ModelStatus::Downloading { downloaded: 2_500_000, total: 0 }, true),
            (ModelStatus::Loading, false),
            (ModelStatus::Ready, false),
            (ModelStatus::Failed("cancelled".into()), false),
            (ModelStatus::Missing, false),
        ] {
            preview.update(cx, |preview, cx: &mut Context<Preview>| {
                preview.service.update(cx, |service, cx| {
                    service.shared.model(model.clone());
                    cx.notify();
                });
            });
            cx.run_until_parked();
            assert_eq!(
                cx.debug_bounds("model-download-progress").is_some(),
                visible,
                "model state {model:?}"
            );
        }
    }

    #[test]
    fn remote_model_requires_separate_upload_consent_and_a_valid_endpoint() {
        let mut preferences = SearchPreferences {
            semantic_enabled: true,
            remote: Some(RemoteSearch {
                endpoint: "https://example.com/embeddings".into(),
                model: "tier-a".into(),
                key_env: "AERO_EMBEDDING_API_KEY".into(),
                dimension: 384,
                allow_uploads: false,
                workspace: String::new(),
            }),
            ..Default::default()
        };
        assert!(configured_model(&preferences).is_err(), "开启语义搜索不等于允许上传");
        preferences.remote.as_mut().unwrap().allow_uploads = true;
        let first = configured_model(&preferences).unwrap();
        assert_ne!(first, aero_embedding::MODEL_ID);
        preferences.remote.as_mut().unwrap().model = "tier-b".into();
        assert_ne!(first, configured_model(&preferences).unwrap());
        preferences.remote.as_mut().unwrap().endpoint = "http://example.com/embeddings".into();
        assert!(configured_model(&preferences).is_err());
        assert_eq!(configured_model(&SearchPreferences::default()).unwrap(), aero_embedding::MODEL_ID);
    }

    #[test]
    fn remote_dimension_defaults_persists_and_changes_cache_identity() {
        let mut preferences: SearchPreferences = toml::from_str(
            "[remote]\nendpoint = 'https://example.com/embeddings'\nmodel = 'tier-a'\nallow_uploads = true\n",
        )
        .unwrap();
        assert_eq!(preferences.remote.as_ref().unwrap().dimension, 384);
        let first = configured_model(&preferences).unwrap();
        preferences.remote.as_mut().unwrap().dimension = 768;
        assert_ne!(first, configured_model(&preferences).unwrap());
        let data = tempfile::tempdir().unwrap();
        save_preferences(data.path(), &preferences).unwrap();
        assert_eq!(SearchPreferences::load(data.path()).remote.unwrap().dimension, 768);
        for dimension in [0, 4097] {
            preferences.remote.as_mut().unwrap().dimension = dimension;
            assert!(configured_model(&preferences).is_err());
        }
    }

    #[test]
    fn remote_preferences_persist_only_an_environment_variable_name() {
        let preferences = SearchPreferences {
            remote: Some(RemoteSearch {
                endpoint: "https://example.com/embeddings".into(),
                model: "tier-a".into(),
                key_env: "AERO_EMBEDDING_API_KEY".into(),
                dimension: 384,
                allow_uploads: false,
                workspace: String::new(),
            }),
            ..Default::default()
        };
        let data = tempfile::tempdir().unwrap();
        save_preferences(data.path(), &preferences).unwrap();
        assert_eq!(SearchPreferences::load(data.path()), preferences);
        let text = std::fs::read_to_string(data.path().join("search.toml")).unwrap();
        assert!(text.contains("key_env = \"AERO_EMBEDDING_API_KEY\""));
        assert!(!text.contains("api_key ="));
    }

    #[gpui_kit::test]
    fn changing_remote_model_requests_a_new_semantic_index(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
        let service = cx.new(|cx| SemanticService::new(workspace, data.path().into(), cx));
        let (shared, revision) = service.update(cx, |service, cx| {
            let revision = service.status().scope_revision;
            let preferences = SearchPreferences {
                remote: Some(RemoteSearch {
                    endpoint: "https://example.com/embeddings".into(),
                    model: "tier-a".into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            service.set_preferences(preferences, cx);
            (service.shared.clone(), revision)
        });
        wait_for(&shared, |status| status.scope_revision > revision);
        service.update(cx, |service, _| service.close_blocking());
    }

    #[gpui_kit::test]
    fn remote_worker_indexes_only_explicitly_authorized_synthetic_notes(cx: &mut gpui_kit::TestAppContext) {
        use std::io::{BufRead, Read, Write};
        let notes = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(notes.path().join("a.md"), "synthetic note\n").unwrap();
        let workspace = Arc::new(Workspace::open(notes.path()).unwrap());
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/embeddings", server.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = std::io::BufReader::new(&mut stream);
            let mut line = String::new();
            let mut length = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["model"], "synthetic-tier");
            assert!(body["input"][0].as_str().unwrap().contains("synthetic note"));
            assert!(!String::from_utf8(bytes).unwrap().contains("a.md"));
            let reply =
                serde_json::json!({"data": [{"index": 0, "embedding": vec![1.; aero_embedding::DIMENSION]}]})
                    .to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.len(), reply).unwrap();
        });
        let service = cx.new(|cx| SemanticService::new(workspace, data.path().into(), cx));
        let shared = service.update(cx, |service, cx| {
            service.set_preferences(
                SearchPreferences {
                    semantic_enabled: true,
                    remote: Some(RemoteSearch {
                        endpoint,
                        model: "synthetic-tier".into(),
                        key_env: String::new(),
                        dimension: 384,
                        allow_uploads: true,
                        workspace: service.workspace_id().to_owned(),
                    }),
                    ..Default::default()
                },
                cx,
            );
            service.shared.activity.store(0, Ordering::Release);
            service.shared.clone()
        });
        wait_for(&shared, |status| matches!(status.phase, SemanticPhase::Ready { notes: 1, chunks: 1 }));
        service.update(cx, |service, _| service.close_blocking());
        worker.join().unwrap();
    }

    #[gpui_kit::test]
    fn remote_dimension_worker_rebuilds_and_queries_after_dimension_change(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use std::io::{BufRead, Read, Write};
        let notes = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(notes.path().join("note.md"), "synthetic dimension passage\n").unwrap();
        let workspace = Arc::new(Workspace::open(notes.path()).unwrap());
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/embeddings", server.local_addr().unwrap());
        let (send, receive) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let worker = std::thread::spawn(move || {
            while !stopping.load(Ordering::Acquire) {
                let (mut stream, _) = match server.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                // Accepted sockets inherit nonblocking mode on macOS.
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = std::io::BufReader::new(&mut stream);
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let dimension = body["dimensions"].as_u64().unwrap() as usize;
                send.send(dimension).unwrap();
                let entries: Vec<_> = body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .map(|(index, _)| serde_json::json!({"index": index, "embedding": vec![1.; dimension]}))
                    .collect();
                let reply = serde_json::json!({"data": entries}).to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });
        let service = cx.new(|cx| SemanticService::new(workspace, data.path().into(), cx));
        let shared = service.update(cx, |service, cx| {
            service.set_preferences(
                SearchPreferences {
                    semantic_enabled: true,
                    remote: Some(RemoteSearch {
                        endpoint,
                        model: "synthetic-tier".into(),
                        dimension: 768,
                        allow_uploads: true,
                        workspace: service.workspace_id().to_owned(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
            );
            service.shared.activity.store(0, Ordering::Release);
            service.shared.clone()
        });
        wait_for(&shared, |status| matches!(status.phase, SemanticPhase::Ready { notes: 1, chunks: 1 }));
        let first = receive.recv_timeout(Duration::from_secs(5)).unwrap();
        let previous = service.update(cx, |service, cx| {
            let previous = service.status();
            let mut preferences = service.preferences().clone();
            preferences.remote.as_mut().unwrap().dimension = 1536;
            service.set_preferences(preferences, cx);
            previous
        });
        wait_for(&shared, |status| {
            status.scope_revision > previous.scope_revision
                && status.revision > previous.revision
                && matches!(status.phase, SemanticPhase::Ready { notes: 1, chunks: 1 })
        });
        let second = receive.recv_timeout(Duration::from_secs(5)).unwrap();
        let reply = Arc::new(Mutex::new(None));
        {
            let mut control = shared.control.lock().unwrap();
            control.query = Some(Query {
                text: "meaning".into(),
                limit: 1,
                reply: reply.clone(),
                cancelled: Arc::new(AtomicBool::new(false)),
            });
        }
        shared.wake.notify_all();
        let deadline = Instant::now() + Duration::from_secs(5);
        let hits = loop {
            if let Some(result) = reply.lock().unwrap().take() {
                break result.unwrap();
            }
            assert!(Instant::now() < deadline, "semantic query timed out");
            std::thread::sleep(Duration::from_millis(5));
        };
        let query_dimension = receive.recv_timeout(Duration::from_secs(5)).unwrap();
        service.update(cx, |service, _| service.close_blocking());
        stop.store(true, Ordering::Release);
        worker.join().unwrap();
        assert_eq!((first, second, query_dimension), (768, 1536, 1536));
        assert_eq!(hits[0].path.as_str(), "note.md");
    }

    #[gpui_kit::test]
    fn remote_upload_permission_cannot_follow_switching_workspaces(cx: &mut gpui_kit::TestAppContext) {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let a = Arc::new(Workspace::open(first.path()).unwrap());
        let b = Arc::new(Workspace::open(second.path()).unwrap());
        let scope = a.id().to_owned();
        let service = cx.new(|cx| SemanticService::new(a, data.path().into(), cx));
        service.update(cx, |service, cx| {
            service.set_preferences(
                SearchPreferences {
                    remote: Some(RemoteSearch {
                        endpoint: "https://example.com/embeddings".into(),
                        model: "tier-a".into(),
                        allow_uploads: true,
                        workspace: scope,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
            )
        });
        service.update(cx, |service, _| service.close_blocking());
        let other = cx.new(|cx| SemanticService::new(b, data.path().into(), cx));
        other.update(cx, |service, _| {
            assert!(
                !service.preferences().remote.as_ref().unwrap().allow_uploads,
                "新 Workspace 不得继承其他 Workspace 的上传授权"
            );
            service.close_blocking();
        });
    }

    #[gpui_kit::test]
    fn async_close_joins_worker_and_persists_pending_preferences(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
        let service = cx.new(|cx| SemanticService::new(workspace, data.path().into(), cx));
        service.update(cx, |s, _| {
            let mut control = s.shared.control.lock().unwrap();
            control.preferences = SearchPreferences::default();
            control.save_preferences = true;
        });
        let close = cx.update(|cx| service.read(cx).close_async(cx));
        cx.foreground_executor().block_on(close);
        cx.update(|cx| assert!(service.read(cx).thread.lock().unwrap().is_none()));
        let stored: SearchPreferences =
            toml::from_str(&std::fs::read_to_string(data.path().join("search.toml")).unwrap()).unwrap();
        assert!(!stored.allow_model_downloads);
    }

    #[test]
    fn search_privacy_defaults_disable_models_and_network() {
        let preferences: SearchPreferences = toml::from_str("").unwrap();
        assert_eq!(preferences, SearchPreferences::default());
        assert!(!preferences.semantic_enabled && !preferences.allow_model_downloads);
    }

    #[test]
    fn shutdown_persists_pending_privacy_revocation() {
        let workspace_dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let workspace = Arc::new(Workspace::open(workspace_dir.path()).unwrap());
        save_preferences(
            data.path(),
            &SearchPreferences { allow_model_downloads: true, ..Default::default() },
        )
        .unwrap();
        let shared = Arc::new(Shared {
            control: Mutex::new(Control {
                preferences: SearchPreferences::default(),
                save_preferences: true,
                download: false,
                rescan: false,
                changed: BTreeSet::new(),
                query: None,
            }),
            status: Mutex::new(SemanticStatus::default()),
            wake: Condvar::new(),
            stopped: AtomicBool::new(true),
            download_cancelled: AtomicBool::new(true),
            activity: AtomicU64::new(0),
        });
        worker_loop(workspace, data.path().to_path_buf(), shared);
        let stored: SearchPreferences =
            toml::from_str(&std::fs::read_to_string(data.path().join("search.toml")).unwrap()).unwrap();
        assert!(!stored.allow_model_downloads, "closing must not lose a pending privacy revocation");
    }

    #[test]
    fn indexing_yields_to_activity_control_and_source_changes() {
        let path = WorkspacePath::new("a.md").unwrap();
        let shared = Shared {
            control: Mutex::new(Control {
                preferences: SearchPreferences { semantic_enabled: true, ..Default::default() },
                save_preferences: false,
                download: false,
                rescan: false,
                changed: BTreeSet::new(),
                query: None,
            }),
            status: Mutex::new(SemanticStatus::default()),
            wake: Condvar::new(),
            stopped: AtomicBool::new(false),
            download_cancelled: AtomicBool::new(false),
            activity: AtomicU64::new(0),
        };
        assert!(!shared.index_interrupted(Some(&path)));
        shared.activity.store(now_millis(), Ordering::Release);
        assert!(shared.index_interrupted(Some(&path)));
        shared.activity.store(0, Ordering::Release);
        shared.control.lock().unwrap().preferences.indexing_paused = true;
        assert!(shared.index_interrupted(Some(&path)));
        shared.control.lock().unwrap().preferences.indexing_paused = false;
        shared.control.lock().unwrap().changed.insert(path.clone());
        assert!(shared.index_interrupted(Some(&path)));
        shared.control.lock().unwrap().changed.clear();
        shared.control.lock().unwrap().query = Some(Query {
            text: "urgent".into(),
            limit: 1,
            reply: Arc::new(Mutex::new(None)),
            cancelled: Arc::new(AtomicBool::new(false)),
        });
        assert!(shared.index_interrupted(Some(&path)));
        shared.control.lock().unwrap().query = None;
        shared.control.lock().unwrap().rescan = true;
        assert!(shared.index_interrupted(Some(&path)));
        shared.control.lock().unwrap().rescan = false;
        shared.control.lock().unwrap().preferences.semantic_enabled = false;
        assert!(shared.index_interrupted(Some(&path)));
        shared.control.lock().unwrap().preferences.semantic_enabled = true;
        shared.stopped.store(true, Ordering::Release);
        assert!(shared.index_interrupted(Some(&path)));
    }

    fn wait_for(shared: &Shared, condition: impl Fn(&SemanticStatus) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let status = shared.status.lock().unwrap().clone();
            if condition(&status) {
                return;
            }
            assert!(Instant::now() < deadline, "worker did not reach expected state: {status:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    struct WorkerTest {
        shared: Arc<Shared>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for WorkerTest {
        fn drop(&mut self) {
            self.shared.stopped.store(true, Ordering::Release);
            self.shared.wake.notify_all();
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
        }
    }

    fn test_query(shared: &Shared, text: &str) -> Vec<SearchHit> {
        let reply = Arc::new(Mutex::new(None));
        shared.control.lock().unwrap().query = Some(Query {
            text: text.into(),
            limit: 20,
            reply: reply.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
        });
        shared.wake.notify_all();
        let start = Instant::now();
        loop {
            if let Some(result) = reply.lock().unwrap().take() {
                eprintln!("semantic query {:?}: {:?}", text, start.elapsed());
                return result.unwrap();
            }
            assert!(start.elapsed() < Duration::from_secs(10), "semantic query timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    #[ignore = "requires AERO_EMBEDDING_TEST_ROOT with the already downloaded pinned model"]
    fn real_worker_indexes_queries_updates_and_stops_offline() {
        let source =
            PathBuf::from(std::env::var_os("AERO_EMBEDDING_TEST_ROOT").unwrap()).canonicalize().unwrap();
        let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target").canonicalize().unwrap();
        assert!(source.starts_with(target));
        assert!(aero_embedding::model_available(&source));
        let workspace_dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let data_path = data.path().canonicalize().unwrap();
        let model = aero_embedding::model_dir(&data_path.join("models"));
        std::fs::create_dir_all(&model).unwrap();
        for file in std::fs::read_dir(aero_embedding::model_dir(&source)).unwrap() {
            let file = file.unwrap();
            std::fs::hard_link(file.path(), model.join(file.file_name())).unwrap();
        }
        std::fs::write(workspace_dir.path().join("empty.md"), "---\ntags: [空白]\n---\n").unwrap();
        let workspace = Arc::new(Workspace::open(workspace_dir.path()).unwrap());
        let shared = Arc::new(Shared {
            control: Mutex::new(Control {
                preferences: SearchPreferences {
                    semantic_enabled: true,
                    indexing_paused: true,
                    ..Default::default()
                },
                save_preferences: false,
                download: false,
                rescan: true,
                changed: BTreeSet::new(),
                query: None,
            }),
            status: Mutex::new(SemanticStatus::default()),
            wake: Condvar::new(),
            stopped: AtomicBool::new(false),
            download_cancelled: AtomicBool::new(false),
            activity: AtomicU64::new(0),
        });
        let worker_shared = shared.clone();
        let worker_path = data_path.clone();
        let thread = std::thread::spawn(move || worker_loop(workspace, worker_path, worker_shared));
        let worker = WorkerTest { shared: shared.clone(), thread: Some(thread) };
        wait_for(&shared, |s| s.phase == SemanticPhase::Paused);
        assert!(test_query(&shared, "喵星人").is_empty());
        shared.control.lock().unwrap().preferences.indexing_paused = false;
        shared.wake.notify_all();
        wait_for(&shared, |s| matches!(s.phase, SemanticPhase::Ready { notes: 1, chunks: 0 }));
        for (name, text) in [
            (
                "cats.md",
                "---\ntags: [动物/宠物]\n---\n\n给猫咪准备干净的饮水和猫粮，定期接种疫苗，陪它玩耍。\n",
            ),
            ("login.md", "忘记登录密码时，可以通过绑定的邮箱重置密码，恢复账户访问。\n"),
            ("travel.md", "乘坐高速铁路去旅行，提前购买车票，记得带身份证进站。\n"),
            ("backup.md", "定期把电脑中的重要文件复制到移动硬盘，避免数据意外丢失。\n"),
        ] {
            std::fs::write(workspace_dir.path().join(name), text).unwrap();
        }
        shared.control.lock().unwrap().rescan = true;
        shared.wake.notify_all();
        let start = Instant::now();
        wait_for(&shared, |s| matches!(s.phase, SemanticPhase::Ready { notes: 5, chunks: 4 }));
        eprintln!("local worker four-note indexing: {:?}", start.elapsed());
        assert_eq!(test_query(&shared, "怎样照顾喵星人？")[0].path.as_str(), "cats.md");
        assert_eq!(test_query(&shared, "忘了口令如何找回账号？")[0].path.as_str(), "login.md");
        let filtered = test_query(&shared, "怎样照顾喵星人？ #动物");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].path.as_str(), "cats.md");
        assert!(test_query(&shared, "怎样照顾喵星人？ -#动物").iter().all(|h| h.path.as_str() != "cats.md"));
        shared.control.lock().unwrap().preferences.indexing_paused = true;
        shared.wake.notify_all();
        wait_for(&shared, |s| s.phase == SemanticPhase::Paused);
        let before_revision = shared.status.lock().unwrap().revision;
        std::fs::write(workspace_dir.path().join("cats.md"), "猫咪需要定期体检，更新记录。\n").unwrap();
        shared.control.lock().unwrap().changed.insert(WorkspacePath::new("cats.md").unwrap());
        assert!(
            test_query(&shared, "喵星人").iter().all(|h| h.path.as_str() != "cats.md"),
            "stale source must not be returned"
        );
        shared.control.lock().unwrap().preferences.indexing_paused = false;
        shared.wake.notify_all();
        wait_for(&shared, |s| matches!(s.phase, SemanticPhase::Ready { notes: 5, chunks: 4 }));
        assert!(test_query(&shared, "喵星人").iter().any(|h| h.body.contains("更新记录")));
        assert!(
            shared.status.lock().unwrap().revision > before_revision,
            "same-count edits must advance the revision"
        );
        shared.control.lock().unwrap().preferences.indexing_paused = true;
        shared.wake.notify_all();
        wait_for(&shared, |s| s.phase == SemanticPhase::Paused);
        std::fs::write(workspace_dir.path().join(".aero/ignore"), "cats.md\n").unwrap();
        shared.control.lock().unwrap().rescan = true;
        assert!(
            test_query(&shared, "喵星人").iter().all(|h| h.path.as_str() != "cats.md"),
            "ignore changes apply before queries even while indexing is paused"
        );
        shared.control.lock().unwrap().preferences.indexing_paused = false;
        shared.wake.notify_all();
        wait_for(&shared, |s| matches!(s.phase, SemanticPhase::Ready { notes: 4, chunks: 3 }));
        std::fs::write(workspace_dir.path().join(".aero/ignore"), "").unwrap();
        shared.control.lock().unwrap().rescan = true;
        shared.wake.notify_all();
        wait_for(&shared, |s| matches!(s.phase, SemanticPhase::Ready { notes: 5, chunks: 4 }));
        std::fs::remove_file(workspace_dir.path().join("cats.md")).unwrap();
        shared.control.lock().unwrap().changed.insert(WorkspacePath::new("cats.md").unwrap());
        shared.wake.notify_all();
        wait_for(&shared, |s| matches!(s.phase, SemanticPhase::Ready { notes: 4, chunks: 3 }));
        assert!(test_query(&shared, "喵星人").iter().all(|h| h.path.as_str() != "cats.md"));
        std::fs::write(
            workspace_dir.path().join("long.md"),
            "很长的笔记会拆分成小批次，输入和查询应该优先。\n\n".repeat(400),
        )
        .unwrap();
        shared.control.lock().unwrap().changed.insert(WorkspacePath::new("long.md").unwrap());
        shared.wake.notify_all();
        wait_for(&shared, |s| matches!(s.phase, SemanticPhase::Indexing { .. }));
        let start = Instant::now();
        assert_eq!(test_query(&shared, "忘了口令如何找回账号？")[0].path.as_str(), "login.md");
        assert!(start.elapsed() < Duration::from_secs(2));
        shared.control.lock().unwrap().preferences.indexing_paused = true;
        shared.wake.notify_all();
        wait_for(&shared, |s| s.phase == SemanticPhase::Paused);
        let start = Instant::now();
        drop(worker);
        eprintln!("worker stopped with pending long note: {:?}", start.elapsed());
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(
            !data_path.join("search.toml").exists(),
            "test never authorized network or changed persisted settings"
        );
    }

    #[test]
    fn worker_reports_missing_model_without_downloading() {
        let workspace_dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let workspace = Arc::new(Workspace::open(workspace_dir.path()).unwrap());
        let shared = Arc::new(Shared {
            control: Mutex::new(Control {
                preferences: SearchPreferences { semantic_enabled: true, ..Default::default() },
                save_preferences: false,
                download: false,
                rescan: true,
                changed: BTreeSet::new(),
                query: None,
            }),
            status: Mutex::new(SemanticStatus::default()),
            wake: Condvar::new(),
            stopped: AtomicBool::new(false),
            download_cancelled: AtomicBool::new(false),
            activity: AtomicU64::new(0),
        });
        let thread_shared = shared.clone();
        let path = data.path().to_path_buf();
        let thread = std::thread::spawn(move || worker_loop(workspace, path, thread_shared));
        let deadline = Instant::now() + Duration::from_secs(2);
        while shared.status.lock().unwrap().phase == SemanticPhase::Disabled && Instant::now() < deadline {
            std::thread::yield_now();
        }
        let status = shared.status.lock().unwrap().clone();
        shared.stopped.store(true, Ordering::Release);
        shared.wake.notify_all();
        thread.join().unwrap();
        assert_eq!(status.phase, SemanticPhase::WaitingForModel);
        assert_eq!(status.model, ModelStatus::Missing);
        assert!(!data.path().join("models").exists(), "enabling cannot silently download a model");
    }
}
