use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Release {
    pub version: String,
    pub target: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub notes: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SignedRelease {
    payload: String,
    signature: String,
}

fn verify_manifest(
    bytes: &[u8],
    public_key: &[u8],
    current: &str,
    target: &str,
) -> Result<Option<Release>, String> {
    if bytes.len() > 64 * 1024 || public_key.len() != 32 {
        return Err("更新清单大小或公钥无效".into());
    }
    let signed: SignedRelease = serde_json::from_slice(bytes).map_err(|_| "更新清单格式无效")?;
    let signature = base64::engine::general_purpose::STANDARD
        .decode(&signed.signature)
        .map_err(|_| "更新签名格式无效")?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public_key)
        .verify(signed.payload.as_bytes(), &signature)
        .map_err(|_| "更新签名校验失败")?;
    let release: Release = serde_json::from_str(&signed.payload).map_err(|_| "更新清单内容无效")?;
    let version = semver::Version::parse(&release.version).map_err(|_| "更新版本无效")?;
    let current = semver::Version::parse(current).map_err(|_| "当前版本无效")?;
    validate_url(&release.url)?;
    if release.target != target
        || release.size == 0
        || release.size > 512 * 1024 * 1024
        || release.sha256.len() != 64
        || !release.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || release.notes.len() > 8192
    {
        return Err("更新平台、大小或指纹无效".into());
    }
    Ok((version > current && version.pre.is_empty()).then_some(release))
}

fn validate_url(address: &str) -> Result<(), String> {
    let url = url::Url::parse(address).map_err(|_| "更新端点无效")?;
    let local = url.host_str().is_some_and(|host| {
        host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
    });
    if !url.has_host()
        || (url.scheme() != "https" && !(cfg!(test) && url.scheme() == "http" && local))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("更新端点须使用 HTTPS，不能包含凭据或查询参数".into());
    }
    Ok(())
}

fn verify_download(path: &Path, release: &Release) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).map_err(|_| "无法读取更新包")?;
    if file.metadata().map_err(|_| "无法读取更新包大小")?.len() != release.size {
        return Err("更新包大小不符".into());
    }
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer).map_err(|_| "更新包读取失败")?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    if format!("{:x}", hash.finalize()) != release.sha256.to_ascii_lowercase() {
        return Err("更新包指纹校验失败".into());
    }
    Ok(())
}

fn replace_bundle(staged: &Path, target: &Path, backup: &Path) -> Result<(), String> {
    if !staged.is_dir() || !target.is_dir() || backup.exists() {
        return Err("更新路径不可用；保留现有应用".into());
    }
    std::fs::rename(target, backup).map_err(|_| "无法保留旧版本")?;
    if std::fs::rename(staged, target).is_err() {
        std::fs::rename(backup, target).map_err(|_| "更新失败，旧版本位于备份路径")?;
        return Err("更新失败，已恢复旧版本".into());
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallReceipt {
    target: PathBuf,
    version: String,
    nonce: String,
}

fn install_receipt(directory: &Path) -> Result<InstallReceipt, String> {
    let file = directory.join("receipt.json");
    if directory.is_symlink()
        || file.is_symlink()
        || !directory.file_name().is_some_and(|name| name.to_string_lossy().starts_with(".aero-update-"))
    {
        return Err("更新恢复目录无效".into());
    }
    let bytes = std::fs::read(&file).map_err(|_| "更新恢复记录不可读")?;
    if bytes.len() > 8192 {
        return Err("更新恢复记录超出预算".into());
    }
    let receipt: InstallReceipt = serde_json::from_slice(&bytes).map_err(|_| "更新恢复记录无效")?;
    if receipt.target.parent() != directory.parent()
        || receipt.target.is_symlink()
        || !receipt.target.extension().is_some_and(|ext| ext == "app")
        || receipt.nonce.is_empty()
        || receipt.nonce.len() > 64
    {
        return Err("更新恢复范围不匹配".into());
    }
    Ok(receipt)
}

fn startup_confirmed(directory: &Path, nonce: &str) -> bool {
    let marker = directory.join("startup-ok");
    !marker.is_symlink()
        && install_receipt(directory).is_ok_and(|receipt| receipt.nonce == nonce)
        && std::fs::read_to_string(marker).is_ok_and(|value| value == nonce)
}

fn restore_failed_install(target: &Path, directory: &Path) -> Result<(), String> {
    let receipt = install_receipt(directory)?;
    let backup = directory.join("previous.app");
    let failed = directory.join("failed.app");
    if receipt.target != target
        || backup.is_symlink()
        || !backup.is_dir()
        || failed.exists()
        || !target.is_dir()
    {
        return Err("更新回滚路径无效，保留已有版本".into());
    }
    std::fs::rename(target, &failed).map_err(|_| "无法保留失败版本")?;
    if std::fs::rename(&backup, target).is_err() {
        std::fs::rename(&failed, target).map_err(|_| "回滚失败，请从更新目录恢复应用")?;
        return Err("回滚失败，当前应用未删除".into());
    }
    Ok(())
}

fn cleanup_confirmed_install(directory: &Path, nonce: &str) -> Result<(), String> {
    if !startup_confirmed(directory, nonce) {
        return Err("未确认启动，旧版本必须保留".into());
    }
    std::fs::remove_dir_all(directory).map_err(|_| "新版本已启动，旧包清理失败".into())
}

pub(crate) fn startup_health_args(args: &mut Vec<String>) -> Option<(PathBuf, String)> {
    let index = args.iter().position(|arg| arg == "--update-startup-health")?;
    if index + 3 != args.len() {
        return None;
    }
    let nonce = args.pop()?;
    let directory = PathBuf::from(args.pop()?);
    args.pop();
    Some((directory, nonce))
}

pub(crate) fn confirm_startup(directory: &Path, nonce: &str) -> Result<(), String> {
    use std::io::Write as _;
    let receipt = install_receipt(directory)?;
    let executable = std::env::current_exe().map_err(|_| "无法确认新版本路径")?;
    if receipt.nonce != nonce
        || receipt.version != env!("CARGO_PKG_VERSION")
        || !executable.ancestors().any(|path| path == receipt.target)
    {
        return Err("启动确认的版本或应用不匹配".into());
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join("startup-ok"))
        .map_err(|_| "无法记录新版本启动")?;
    file.write_all(nonce.as_bytes()).and_then(|_| file.sync_all()).map_err(|_| "启动确认写入失败".into())
}

fn launch_bundle(target: &Path, health: Option<(&Path, &str)>) -> Result<std::process::Child, String> {
    let executable = bundle_field(target, "CFBundleExecutable")?;
    if executable.is_empty() || executable.contains(['/', '\\']) {
        return Err("应用可执行路径无效".into());
    }
    let mut command = std::process::Command::new(target.join("Contents/MacOS").join(executable));
    if let Some((directory, nonce)) = health {
        command.arg("--update-startup-health").arg(directory).arg(nonce);
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| "无法启动新版本应用".into())
}

#[derive(Clone)]
struct Channel {
    address: String,
    key: Vec<u8>,
}

impl Channel {
    fn configured() -> Result<Option<Self>, String> {
        match (option_env!("AERO_UPDATE_URL"), option_env!("AERO_UPDATE_PUBLIC_KEY")) {
            (None, None) => Ok(None),
            (Some(address), Some(key)) => {
                validate_url(address)?;
                let key =
                    base64::engine::general_purpose::STANDARD.decode(key).map_err(|_| "更新公钥格式无效")?;
                if key.len() != 32 {
                    return Err("更新公钥必须为 32 字节 Ed25519 公钥".into());
                }
                Ok(Some(Self { address: address.to_owned(), key }))
            }
            _ => Err("更新渠道缺少端点或公钥".into()),
        }
    }

    fn check(&self) -> Result<Option<Release>, String> {
        use std::io::Read as _;
        validate_url(&self.address)?;
        let response = agent().get(&self.address).call().map_err(|_| "无法连接更新渠道")?;
        if !response.status().is_success() {
            return Err("更新渠道返回错误；不会跟随重定向".into());
        }
        let mut bytes = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(65537)
            .read_to_end(&mut bytes)
            .map_err(|_| "更新清单读取失败")?;
        verify_manifest(&bytes, &self.key, env!("CARGO_PKG_VERSION"), env!("AERO_BUILD_TARGET"))
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(std::time::Duration::from_secs(90)))
        .build()
        .into()
}

fn download(release: &Release, path: &Path) -> Result<(), String> {
    use std::io::{Read as _, Write as _};
    validate_url(&release.url)?;
    let response = agent().get(&release.url).call().map_err(|_| "下载更新失败")?;
    if !response.status().is_success() {
        return Err("更新包服务器返回错误".into());
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| "无法创建更新临时文件")?;
    let mut reader = response.into_body().into_reader().take(release.size + 1);
    let mut buffer = [0; 65536];
    loop {
        let count = reader.read(&mut buffer).map_err(|_| "更新包下载中断")?;
        if count == 0 {
            break;
        }
        file.write_all(&buffer[..count]).map_err(|_| "更新包写入失败")?;
    }
    file.sync_all().map_err(|_| "更新包落盘失败")?;
    verify_download(path, release)
}

fn saved_shutdown(directory: &Path, pid: u32) -> Result<(), String> {
    let marker = directory.join("shutdown-ok");
    if marker.is_symlink()
        || std::fs::read_to_string(&marker).map_err(|_| "没有保存成功确认，更新取消")? != pid.to_string()
    {
        return Err("保存确认无效，更新取消".into());
    }
    Ok(())
}

struct ShutdownTicket(Option<PathBuf>);
impl gpui_kit::Global for ShutdownTicket {}

pub(crate) fn cancel_pending(cx: &mut gpui_kit::App) {
    if cx.has_global::<ShutdownTicket>() {
        cx.global_mut::<ShutdownTicket>().0 = None;
    }
}

pub(crate) fn confirm_saved_quit(cx: &mut gpui_kit::App) -> Result<(), String> {
    use std::io::Write as _;
    if !cx.has_global::<ShutdownTicket>() {
        return Ok(());
    }
    let Some(path) = cx.global_mut::<ShutdownTicket>().0.take() else { return Ok(()) };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path.join("shutdown-ok"))
        .map_err(|_| "无法确认保存成功，更新取消")?;
    file.write_all(std::process::id().to_string().as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|_| "保存确认写入失败，更新取消".to_owned())
}

struct Prepared {
    directory: tempfile::TempDir,
    target: PathBuf,
    version: String,
}

fn bundle_field(app: &Path, field: &str) -> Result<String, String> {
    let output = std::process::Command::new("/usr/bin/plutil")
        .args(["-extract", field, "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"))
        .output()
        .map_err(|_| "无法读取应用身份")?;
    if !output.status.success() {
        return Err("应用身份无效".into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn signing_team(app: &Path) -> Result<String, String> {
    let output = std::process::Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=4"])
        .arg(app)
        .output()
        .map_err(|_| "无法检查应用签名")?;
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))
        .filter(|team| !team.is_empty() && *team != "not set")
        .map(str::to_owned)
        .ok_or_else(|| "自动安装需要 Developer ID 签名的应用".into())
}

fn verify_bundle(staged: &Path, target: &Path, version: &str) -> Result<(), String> {
    if staged.is_symlink() || target.is_symlink() {
        return Err("更新不能替换符号链接应用".into());
    }
    let status = std::process::Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(staged)
        .status()
        .map_err(|_| "无法校验新版本签名")?;
    if !status.success()
        || signing_team(staged)? != signing_team(target)?
        || bundle_field(staged, "CFBundleIdentifier")? != bundle_field(target, "CFBundleIdentifier")?
        || bundle_field(staged, "CFBundleShortVersionString")? != version
    {
        return Err("新版本身份、版本或签名不匹配".into());
    }
    Ok(())
}

fn prepare(release: &Release) -> Result<Prepared, String> {
    if !cfg!(target_os = "macos") {
        return Err("自动安装目前仅支持 macOS".into());
    }
    let executable = std::env::current_exe().map_err(|_| "无法定位当前应用")?;
    let target = executable
        .ancestors()
        .find(|path| path.extension().is_some_and(|ext| ext == "app"))
        .ok_or("开发命令行构建不支持自动替换；请使用已签名应用包")?
        .to_owned();
    signing_team(&target)?;
    let directory = tempfile::Builder::new()
        .prefix(".aero-update-")
        .tempdir_in(target.parent().ok_or("应用路径无效")?)
        .map_err(|_| "应用目录不可写；不会请求提权")?;
    let package = directory.path().join("update.dmg");
    download(release, &package)?;
    let mount = directory.path().join("mount");
    std::fs::create_dir(&mount).map_err(|_| "无法创建更新挂载点")?;
    let status = std::process::Command::new("/usr/bin/hdiutil")
        .args(["attach", "-readonly", "-nobrowse", "-quiet", "-mountpoint"])
        .arg(&mount)
        .arg(&package)
        .status()
        .map_err(|_| "无法挂载更新包")?;
    if !status.success() {
        return Err("更新包挂载失败".into());
    }
    let result = (|| {
        let app = mount.join("Aero.app");
        verify_bundle(&app, &target, &release.version)?;
        let staged = directory.path().join("Aero.app");
        let status = std::process::Command::new("/usr/bin/ditto")
            .arg(app)
            .arg(&staged)
            .status()
            .map_err(|_| "复制新版本失败")?;
        if !status.success() {
            return Err("复制新版本失败".into());
        }
        verify_bundle(&staged, &target, &release.version)
    })();
    let _ = std::process::Command::new("/usr/bin/hdiutil").args(["detach", "-quiet"]).arg(&mount).status();
    result?;
    Ok(Prepared { directory, target, version: release.version.clone() })
}

impl Prepared {
    fn launch(self) -> Result<PathBuf, String> {
        let path = self.directory.keep();
        let executable = std::env::current_exe().map_err(|_| "无法启动更新助手")?;
        std::process::Command::new(executable)
            .arg("--apply-staged-update")
            .arg(std::process::id().to_string())
            .arg(path.join("Aero.app"))
            .arg(&self.target)
            .arg(&self.version)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|_| "无法启动更新助手")?;
        Ok(path)
    }
}

pub(crate) fn apply_from_args(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("--apply-staged-update") {
        return None;
    }
    let apply = || -> Result<(), String> {
        if !cfg!(target_os = "macos") || args.len() != 5 {
            return Err("更新助手参数无效".into());
        }
        let pid = args[1].parse::<i32>().ok().filter(|pid| *pid > 1).ok_or("更新父进程无效")?;
        let staged = Path::new(&args[2]);
        let target = Path::new(&args[3]);
        let version = &args[4];
        let new_version = semver::Version::parse(version).map_err(|_| "更新版本无效")?;
        let current = semver::Version::parse(&bundle_field(target, "CFBundleShortVersionString")?)
            .map_err(|_| "已安装版本无效")?;
        if new_version <= current
            || !target.extension().is_some_and(|ext| ext == "app")
            || !staged.parent().is_some_and(|parent| {
                parent.file_name().is_some_and(|name| name.to_string_lossy().starts_with(".aero-update-"))
                    && parent.parent() == target.parent()
            })
        {
            return Err("更新版本或暂存位置无效".into());
        }
        #[cfg(unix)]
        // SAFETY: The fresh helper owns no open resources; only inherited nonstandard descriptors are closed.
        unsafe {
            for fd in 3..libc::getdtablesize() {
                libc::close(fd);
            }
        }
        let started = std::time::Instant::now();
        loop {
            // SAFETY: Signal zero only checks the positive process ID; it does not send a signal.
            if unsafe { libc::kill(pid, 0) } != 0 {
                break;
            }
            if started.elapsed() > std::time::Duration::from_secs(60) {
                return Err("退出保存未完成，更新取消".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        saved_shutdown(staged.parent().ok_or("更新暂存路径无效")?, pid as u32)?;
        verify_bundle(staged, target, version)?;
        let backup = staged.parent().ok_or("更新暂存路径无效")?.join("previous.app");
        let directory = staged.parent().ok_or("更新暂存路径无效")?;
        let nonce = uuid::Uuid::new_v4().to_string();
        let receipt =
            InstallReceipt { target: target.to_owned(), version: version.clone(), nonce: nonce.clone() };
        let bytes = serde_json::to_vec(&receipt).map_err(|_| "无法生成更新恢复记录")?;
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join("receipt.json"))
            .map_err(|_| "无法创建更新恢复记录")?;
        file.write_all(&bytes).and_then(|_| file.sync_all()).map_err(|_| "无法保存更新恢复记录")?;
        replace_bundle(staged, target, &backup)?;
        let mut child = match launch_bundle(target, Some((directory, &nonce))) {
            Ok(child) => child,
            Err(error) => {
                restore_failed_install(target, directory)?;
                let _ = launch_bundle(target, None);
                return Err(error);
            }
        };
        let started = std::time::Instant::now();
        loop {
            if startup_confirmed(directory, &nonce) {
                return cleanup_confirmed_install(directory, &nonce);
            }
            if child.try_wait().map_err(|_| "无法检查新版本进程")?.is_some() {
                break;
            }
            if started.elapsed() > std::time::Duration::from_secs(30) {
                child.kill().map_err(|_| "新版本未确认启动，无法停止进程；旧版本仍在备份目录")?;
                let _ = child.wait();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        restore_failed_install(target, directory)?;
        let _ = launch_bundle(target, None);
        Err("新版本启动未确认，已回滚到旧版本".into())
    };
    Some(if apply().is_ok() { 0 } else { 1 })
}

use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, IntoElement, Render, Window, div, px};

struct UpdateView {
    message: String,
    busy: bool,
    release: Option<Release>,
    ready: Option<Prepared>,
}

impl UpdateView {
    fn check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let channel = match Channel::configured() {
            Ok(Some(channel)) => channel,
            Ok(None) => {
                self.message = "这个构建未配置签名更新渠道，不会联网检查。".into();
                cx.notify();
                return;
            }
            Err(error) => {
                self.message = error;
                cx.notify();
                return;
            }
        };
        self.busy = true;
        self.message = "正在检查签名更新清单…".into();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { channel.check() }).await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.busy = false;
                match result {
                    Ok(Some(release)) => {
                        this.message = format!("可更新到 {}\n{}", release.version, release.notes);
                        this.release = Some(release);
                    }
                    Ok(None) => this.message = "当前已是此渠道的最新稳定版本。".into(),
                    Err(error) => this.message = error,
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(release) = self.release.clone() else { return };
        self.busy = true;
        self.message = "正在下载并校验更新包和应用签名；当前应用保持不变…".into();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { prepare(&release) }).await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.busy = false;
                match result { Ok(ready) => { this.message = "更新已验证。安装前将保存所有笔记，退出后替换应用并重新打开；旧版本保留在备份目录。".into(); this.ready = Some(ready); }, Err(error) => this.message = error }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    fn install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ready) = self.ready.take() else { return };
        match ready.launch() {
            Ok(path) => {
                cx.set_global(ShutdownTicket(Some(path)));
                self.message = "等待保存与退出；保存失败时不会安装更新。".into();
                self.busy = true;
                window.close_dialog(cx);
                window.dispatch_action(Box::new(crate::actions::Quit), cx);
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }
}

impl Render for UpdateView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .debug_selector(|| "update-panel".into())
            .gap_3()
            .p_2()
            .child(format!("当前版本 {}", env!("AERO_BUILD_VERSION")))
            .child(div().text_color(cx.theme().muted_foreground).child(self.message.clone()))
            .child(
                Button::new("check-update")
                    .label("重新检查")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.check(window, cx))),
            )
            .when(self.release.is_some() && self.ready.is_none(), |el| {
                el.child(
                    Button::new("download-update")
                        .label("下载并验证")
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, window, cx| this.download(window, cx))),
                )
            })
            .when(self.ready.is_some(), |el| {
                el.child(
                    Button::new("install-update")
                        .label("保存并重启安装")
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, window, cx| this.install(window, cx))),
                )
            })
    }
}

pub(crate) fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        let mut view = UpdateView { message: String::new(), busy: false, release: None, ready: None };
        view.check(window, cx);
        view
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title("检查更新").width(px(480.)).child(view.clone()).footer(
            Button::new("close-update").label("关闭").on_click(|_, window, cx| window.close_dialog(cx)),
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair as _};

    fn signed(release: &Release) -> (Vec<u8>, Vec<u8>) {
        let key = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let payload = serde_json::to_string(release).unwrap();
        let signature =
            base64::engine::general_purpose::STANDARD.encode(key.sign(payload.as_bytes()).as_ref());
        (
            serde_json::to_vec(&SignedRelease { payload, signature }).unwrap(),
            key.public_key().as_ref().to_vec(),
        )
    }

    fn release() -> Release {
        Release {
            version: "0.2.0".into(),
            target: "aarch64-apple-darwin".into(),
            url: "https://example.com/Aero.dmg".into(),
            sha256: "ab".repeat(32),
            size: 128,
            notes: "synthetic release".into(),
        }
    }

    #[test]
    fn update_http_downloads_signed_synthetic_release_and_rejects_redirects() {
        use sha2::{Digest, Sha256};
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let mut release = release();
        release.target = env!("AERO_BUILD_TARGET").into();
        release.url = format!("http://{address}/package.dmg");
        release.size = 17;
        release.sha256 = format!("{:x}", Sha256::digest(b"synthetic package"));
        let (manifest, key) = signed(&release);
        let worker = std::thread::spawn(move || {
            for body in [manifest, b"synthetic package".to_vec(), Vec::new()] {
                let (mut stream, _) = server.accept().unwrap();
                stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                let mut request = [0; 4096];
                assert!(stream.read(&mut request).unwrap() > 0);
                if body.is_empty() {
                    write!(stream, "HTTP/1.1 302 Found\r\nLocation: https://example.com/redirect\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                } else {
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .unwrap();
                    stream.write_all(&body).unwrap();
                }
            }
        });
        let channel = Channel { address: format!("http://{address}/manifest"), key };
        let available = channel.check().unwrap().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("package.dmg");
        download(&available, &package).unwrap();
        assert_eq!(std::fs::read(&package).unwrap(), b"synthetic package");
        assert!(channel.check().is_err());
        worker.join().unwrap();
    }

    #[test]
    fn update_helper_requires_a_successful_save_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        assert!(saved_shutdown(dir.path(), 123).is_err(), "强制结束没有保存确认时不能安装");
        std::fs::write(dir.path().join("shutdown-ok"), "124").unwrap();
        assert!(saved_shutdown(dir.path(), 123).is_err());
        std::fs::write(dir.path().join("shutdown-ok"), "123").unwrap();
        saved_shutdown(dir.path(), 123).unwrap();
    }

    #[gpui_kit::test]
    fn update_quit_confirmation_is_written_only_for_uncancelled_install(cx: &mut gpui_kit::TestAppContext) {
        let cancelled = tempfile::tempdir().unwrap();
        let saved = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            cx.set_global(ShutdownTicket(Some(cancelled.path().to_owned())));
            cancel_pending(cx);
            confirm_saved_quit(cx).unwrap();
            assert!(saved_shutdown(cancelled.path(), std::process::id()).is_err());
            cx.set_global(ShutdownTicket(Some(saved.path().to_owned())));
            confirm_saved_quit(cx).unwrap();
            saved_shutdown(saved.path(), std::process::id()).unwrap();
            confirm_saved_quit(cx).unwrap();
        });
    }

    #[test]
    fn invalid_update_helper_arguments_never_modify_the_current_app() {
        assert!(apply_from_args(&[]).is_none());
        assert_eq!(
            apply_from_args(&[
                "--apply-staged-update".into(),
                "0".into(),
                "/tmp/missing".into(),
                "/tmp/Aero.app".into(),
                "0.2.0".into()
            ]),
            Some(1)
        );
    }

    #[test]
    fn update_download_checks_exact_size_and_hash_without_replacing_files() {
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("download.dmg");
        std::fs::write(&path, b"synthetic package").unwrap();
        let mut release = release();
        release.size = 17;
        release.sha256 = format!("{:x}", Sha256::digest(b"synthetic package"));
        assert!(verify_download(&path, &release).is_ok());
        release.size = 16;
        assert!(verify_download(&path, &release).is_err());
        release.size = 17;
        release.sha256 = "0".repeat(64);
        assert!(verify_download(&path, &release).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"synthetic package");
    }

    #[test]
    fn update_replacement_keeps_a_backup_and_rolls_back_failed_publication() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Aero.app");
        let staged = dir.path().join("new.app");
        let backup = dir.path().join("previous.app");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("version"), "old").unwrap();
        assert!(replace_bundle(&staged, &target, &backup).is_err());
        assert_eq!(std::fs::read_to_string(target.join("version")).unwrap(), "old");
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("version"), "new").unwrap();
        replace_bundle(&staged, &target, &backup).unwrap();
        assert_eq!(std::fs::read_to_string(target.join("version")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(backup.join("version")).unwrap(), "old");
        assert!(replace_bundle(&staged, &target, &backup).is_err());
        assert_eq!(std::fs::read_to_string(backup.join("version")).unwrap(), "old");
    }

    #[test]
    fn update_health_requires_matching_confirmation_before_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let update = tempfile::Builder::new().prefix(".aero-update-").tempdir_in(dir.path()).unwrap();
        let target = dir.path().join("Aero.app");
        let receipt = InstallReceipt { target, version: "0.2.0".into(), nonce: "session-test".into() };
        std::fs::write(update.path().join("receipt.json"), serde_json::to_vec(&receipt).unwrap()).unwrap();
        std::fs::create_dir(update.path().join("previous.app")).unwrap();
        assert!(!startup_confirmed(update.path(), "session-test"));
        assert!(
            cleanup_confirmed_install(update.path(), "session-test").is_err(),
            "未确认启动不能删除旧版本"
        );
        std::fs::write(update.path().join("startup-ok"), "wrong-session").unwrap();
        assert!(!startup_confirmed(update.path(), "session-test"));
        std::fs::write(update.path().join("startup-ok"), "session-test").unwrap();
        assert!(startup_confirmed(update.path(), "session-test"));
        cleanup_confirmed_install(update.path(), "session-test").unwrap();
        assert!(!update.path().exists(), "启动确认后才清理专属旧包目录");
    }

    #[test]
    fn update_health_failure_restores_old_bundle_and_keeps_failed_version() {
        let dir = tempfile::tempdir().unwrap();
        let update = tempfile::Builder::new().prefix(".aero-update-").tempdir_in(dir.path()).unwrap();
        let target = dir.path().join("Aero.app");
        let receipt =
            InstallReceipt { target: target.clone(), version: "0.2.0".into(), nonce: "session-test".into() };
        std::fs::write(update.path().join("receipt.json"), serde_json::to_vec(&receipt).unwrap()).unwrap();
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("version"), "new").unwrap();
        std::fs::create_dir(update.path().join("previous.app")).unwrap();
        std::fs::write(update.path().join("previous.app/version"), "old").unwrap();
        restore_failed_install(&target, update.path()).unwrap();
        assert_eq!(std::fs::read_to_string(target.join("version")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(update.path().join("failed.app/version")).unwrap(), "new");
        assert!(restore_failed_install(&target, update.path()).is_err());
    }

    #[test]
    fn signed_update_accepts_newer_matching_target_and_rejects_tampering() {
        let (bytes, key) = signed(&release());
        let verified = verify_manifest(&bytes, &key, "0.1.0", "aarch64-apple-darwin").unwrap().unwrap();
        assert_eq!(verified.version, "0.2.0");
        let mut envelope: SignedRelease = serde_json::from_slice(&bytes).unwrap();
        envelope.payload = envelope.payload.replace("0.2.0", "9.0.0");
        assert!(
            verify_manifest(&serde_json::to_vec(&envelope).unwrap(), &key, "0.1.0", "aarch64-apple-darwin")
                .is_err()
        );
        assert!(verify_manifest(&bytes, &[9; 32], "0.1.0", "aarch64-apple-darwin").is_err());
    }

    #[test]
    fn signed_update_never_downgrades_or_crosses_platforms() {
        let (bytes, key) = signed(&release());
        assert!(verify_manifest(&bytes, &key, "0.2.0", "aarch64-apple-darwin").unwrap().is_none());
        assert!(verify_manifest(&bytes, &key, "1.0.0", "aarch64-apple-darwin").unwrap().is_none());
        assert!(verify_manifest(&bytes, &key, "0.1.0", "x86_64-pc-windows-msvc").is_err());
    }

    #[test]
    fn signed_update_refuses_unsafe_urls_sizes_and_checksums() {
        for mutate in 0..4 {
            let mut release = release();
            match mutate {
                0 => release.url = "http://example.com/Aero.dmg".into(),
                1 => release.url = "https://secret@example.com/Aero.dmg".into(),
                2 => release.size = 0,
                _ => release.sha256 = "invalid".into(),
            }
            let (bytes, key) = signed(&release);
            assert!(verify_manifest(&bytes, &key, "0.1.0", "aarch64-apple-darwin").is_err());
        }
    }
}
