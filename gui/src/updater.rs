use anyhow::{Context as _, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use std::ffi::c_void;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::Duration;
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_URL, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpQueryOption, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::core::PCWSTR;

pub const GITHUB_OWNER: &str = "saladfinger123";
pub const GITHUB_REPO: &str = "win-audio-recorder";
pub const RELEASES_PAGE_URL: &str = "https://github.com/saladfinger123/win-audio-recorder/releases";
const LATEST_API_URL: &str =
    "https://api.github.com/repos/saladfinger123/win-audio-recorder/releases/latest";
const LATEST_WEB_URL: &str =
    "https://github.com/saladfinger123/win-audio-recorder/releases/latest";
const CHECKSUMS_ASSET_NAME: &str = "SHA256SUMS.txt";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

const MAX_API_BODY_BYTES: usize = 512 * 1024;
const MAX_CHECKSUMS_BODY_BYTES: usize = 64 * 1024;
const DOWNLOAD_CHUNK_SIZE: usize = 64 * 1024;

pub const STAGE_DOWNLOADING: u8 = 0;
pub const STAGE_VERIFYING: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: Option<u64>,
    pub checksums_url: String,
    pub release_url: String,
    pub summary: Option<String>,
}

impl ReleaseInfo {
    pub fn mock_for_test() -> Self {
        let asset_name = target_asset_name().to_string();
        Self {
            version: "99.0.0".to_string(),
            tag_name: "v99.0.0".to_string(),
            asset_url: format!(
                "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/v99.0.0/{asset_name}"
            ),
            asset_size: Some(12_800_000),
            checksums_url: format!(
                "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/v99.0.0/{CHECKSUMS_ASSET_NAME}"
            ),
            release_url: RELEASES_PAGE_URL.to_string(),
            summary: Some("测试模拟新版本：支持一键原地更新与 SHA-256 校验".to_string()),
            asset_name,
        }
    }
}

#[derive(Debug, Default)]
pub struct UpdateProgress {
    pub downloaded_bytes: AtomicU64,
    pub total_bytes: AtomicU64,
    pub stage: AtomicU8,
    pub cancelled: AtomicBool,
}

impl UpdateProgress {
    pub fn new(initial_total: Option<u64>) -> Arc<Self> {
        Arc::new(Self {
            downloaded_bytes: AtomicU64::new(0),
            total_bytes: AtomicU64::new(initial_total.unwrap_or(0)),
            stage: AtomicU8::new(STAGE_DOWNLOADING),
            cancelled: AtomicBool::new(false),
        })
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateDownloadOutcome {
    /// 已通过 SHA-256 校验并暂存在当前程序同目录的 `.new` 文件中，随时可原地交换重启。
    Staged { staged_path: PathBuf },
    /// 已通过 SHA-256 校验，但当前程序所在目录无写入权限，已保存在临时目录供手动替换。
    FallbackSaved { temp_file: PathBuf, reason: String },
}

pub fn target_asset_name() -> &'static str {
    #[cfg(target_arch = "aarch64")]
    {
        "win-audio-recorder-gui-win-arm64.exe"
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        "win-audio-recorder-gui-win-x64.exe"
    }
}

/// 严格解析三段正式版语义化版本号（拒绝含 `-` 的预发布后缀）。
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let cleaned = raw.trim().trim_start_matches(['v', 'V']);
    if cleaned.is_empty() || cleaned.contains('-') || cleaned.contains('+') {
        return None;
    }
    let mut parts = cleaned.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// 解析 `SHA256SUMS.txt` 中指定文件名的 64 位小写十六进制摘要（兼容 UTF-8 BOM 与多空格）。
pub fn parse_sha256sums(content: &str, asset_name: &str) -> Option<String> {
    let trimmed_content = content.trim_start_matches('\u{feff}');
    for line in trimmed_content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name.eq_ignore_ascii_case(asset_name)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// 从 GitHub Release body 中提取首条适合卡片/横幅展示的简短变更摘要。
pub fn extract_release_summary(body: &str) -> Option<String> {
    for raw_line in body.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        // 跳过 Markdown 标题、分割线与自动生成的 Full Changelog 链接
        if line.starts_with('#')
            || line.starts_with("---")
            || line.starts_with("**Full Changelog**")
            || line.starts_with("Full Changelog")
        {
            continue;
        }
        line = line
            .trim_start_matches(['-', '*', '•', ' '])
            .trim();
        if line.is_empty() {
            continue;
        }
        // 去除常见内联 Markdown 符号（粗体/代码标记）
        let cleaned = line.replace("**", "").replace('`', "");
        let cleaned = cleaned.trim();
        if cleaned.is_empty() {
            continue;
        }
        let max_chars = 84;
        let summary = if cleaned.chars().count() > max_chars {
            let truncated: String = cleaned.chars().take(max_chars).collect();
            format!("{truncated}…")
        } else {
            cleaned.to_string()
        };
        return Some(summary);
    }
    None
}

fn extract_tag_from_release_url(url: &str) -> Option<String> {
    let without_query = url.split(['?', '#']).next()?;
    let marker = "/releases/tag/";
    let idx = without_query.find(marker)?;
    let tag = without_query[idx + marker.len()..].trim_matches('/');
    if tag.is_empty() || tag.contains('/') {
        return None;
    }
    Some(tag.to_string())
}

fn is_trusted_github_https_url(url: &str) -> bool {
    let Ok(parsed) = parse_https_url(url) else {
        return false;
    };
    let host = parsed.host.to_ascii_lowercase();
    host == "github.com"
        || host == "api.github.com"
        || host.ends_with(".githubusercontent.com")
}

// ============================================================================
// 轻量纯 Rust HTTPS URL 解析 + WinHTTP 原生零膨胀客户端
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedHttpsUrl {
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_https_url(url: &str) -> Result<ParsedHttpsUrl> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| anyhow!("仅允许使用 HTTPS 链接进行更新：{url}"))?;
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        bail!("无效的更新链接主机：{url}");
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => {
            let parsed_port = p
                .parse::<u16>()
                .with_context(|| format!("无效端口号：{url}"))?;
            (h.to_string(), parsed_port)
        }
        _ => (authority.to_string(), 443u16),
    };
    Ok(ParsedHttpsUrl {
        host,
        port,
        path_and_query: path_and_query.to_string(),
    })
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct WinHttpHandle(*mut c_void);

impl WinHttpHandle {
    fn from_raw(ptr: *mut c_void) -> Option<Self> {
        if ptr.is_null() { None } else { Some(Self(ptr)) }
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn open_winhttp_session() -> Result<WinHttpHandle> {
    let ua = to_wide_null(&format!("win-audio-recorder-gui/{APP_VERSION}"));
    unsafe {
        let ptr = WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        let session = WinHttpHandle::from_raw(ptr).or_else(|| {
            let fallback = WinHttpOpen(
                PCWSTR(ua.as_ptr()),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
            WinHttpHandle::from_raw(fallback)
        });
        let session = session.ok_or_else(|| anyhow!("初始化 Windows WinHTTP 会话失败"))?;
        let _ = WinHttpSetTimeouts(session.as_ptr(), 10_000, 10_000, 15_000, 30_000);
        Ok(session)
    }
}

struct HttpRequestHandles {
    _session: WinHttpHandle,
    _connect: WinHttpHandle,
    request: WinHttpHandle,
    status_code: u32,
    content_length: Option<u64>,
    final_url: Option<String>,
}

fn send_https_request(verb: &str, url: &str, extra_headers: Option<&str>) -> Result<HttpRequestHandles> {
    if !is_trusted_github_https_url(url) {
        bail!("拒绝访问非官方 GitHub 更新地址：{url}");
    }
    let parsed = parse_https_url(url)?;
    let session = open_winhttp_session()?;

    let host_w = to_wide_null(&parsed.host);
    let verb_w = to_wide_null(verb);
    let path_w = to_wide_null(&parsed.path_and_query);

    unsafe {
        let connect = WinHttpHandle::from_raw(WinHttpConnect(
            session.as_ptr(),
            PCWSTR(host_w.as_ptr()),
            parsed.port,
            0,
        ))
        .ok_or_else(|| anyhow!("连接更新服务器 {} 失败", parsed.host))?;

        let request = WinHttpHandle::from_raw(WinHttpOpenRequest(
            connect.as_ptr(),
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))
        .ok_or_else(|| anyhow!("创建 HTTPS 请求失败"))?;

        let headers_buf: Option<Vec<u16>> = extra_headers.map(|h| h.encode_utf16().collect());
        WinHttpSendRequest(
            request.as_ptr(),
            headers_buf.as_deref(),
            None,
            0,
            0,
            0,
        )
        .context("发送更新请求失败，请检查网络连接或系统代理")?;

        WinHttpReceiveResponse(request.as_ptr(), std::ptr::null_mut())
            .context("等待更新服务器响应超时或连接中断")?;

        let mut status_code: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.as_ptr(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .context("读取 HTTP 状态码失败")?;

        let content_length = query_content_length(request.as_ptr());
        let final_url = query_final_url(request.as_ptr());

        Ok(HttpRequestHandles {
            _session: session,
            _connect: connect,
            request,
            status_code,
            content_length,
            final_url,
        })
    }
}

unsafe fn query_content_length(request: *mut c_void) -> Option<u64> {
    let mut buf = [0u16; 32];
    let mut byte_len = (buf.len() * 2) as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(buf.as_mut_ptr().cast()),
            &mut byte_len,
            std::ptr::null_mut(),
        )
    };
    if ok.is_err() || byte_len == 0 {
        return None;
    }
    let u16_len = (byte_len as usize / 2).min(buf.len());
    let text = String::from_utf16_lossy(&buf[..u16_len]);
    text.trim_end_matches('\0').trim().parse::<u64>().ok()
}

unsafe fn query_final_url(request: *mut c_void) -> Option<String> {
    let mut byte_len: u32 = 0;
    let _ = unsafe { WinHttpQueryOption(request, WINHTTP_OPTION_URL, None, &mut byte_len) };
    if byte_len < 2 || byte_len > 16 * 1024 {
        return None;
    }
    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    let mut actual = (buf.len() * 2) as u32;
    let ok = unsafe {
        WinHttpQueryOption(
            request,
            WINHTTP_OPTION_URL,
            Some(buf.as_mut_ptr().cast()),
            &mut actual,
        )
    };
    if ok.is_err() {
        return None;
    }
    let u16_len = (actual as usize / 2).min(buf.len());
    let text = String::from_utf16_lossy(&buf[..u16_len]);
    Some(text.trim_end_matches('\0').to_string())
}

fn read_response_bytes(request: *mut c_void, max_bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        let mut read_len: u32 = 0;
        unsafe {
            WinHttpReadData(
                request,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut read_len,
            )
            .context("读取响应数据失败")?;
        }
        if read_len == 0 {
            break;
        }
        if out.len().saturating_add(read_len as usize) > max_bytes {
            bail!("服务器返回数据超过预期上限");
        }
        out.extend_from_slice(&chunk[..read_len as usize]);
    }
    Ok(out)
}

// ============================================================================
// GitHub Latest Release 检查（API 主通道 + 限流 302 重定向降级）
// ============================================================================

pub fn check_latest_release(current_version: &str) -> Result<Option<ReleaseInfo>> {
    let api_resp = send_https_request(
        "GET",
        LATEST_API_URL,
        Some("Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n"),
    )?;

    if api_resp.status_code == 200 {
        let body = read_response_bytes(api_resp.request.as_ptr(), MAX_API_BODY_BYTES)?;
        let text = String::from_utf8(body).context("GitHub API 响应不是合法 UTF-8")?;
        return parse_github_release_json(&text, current_version, target_asset_name());
    }

    if api_resp.status_code == 403 || api_resp.status_code == 429 {
        return check_latest_via_web_redirect(current_version);
    }

    bail!("检查更新失败（GitHub 返回状态码 {}）", api_resp.status_code);
}

fn check_latest_via_web_redirect(current_version: &str) -> Result<Option<ReleaseInfo>> {
    let resp = send_https_request("HEAD", LATEST_WEB_URL, None)?;
    if !(200..400).contains(&resp.status_code) {
        bail!("检查更新失败（降级通道返回状态码 {}）", resp.status_code);
    }
    let final_url = resp
        .final_url
        .ok_or_else(|| anyhow!("无法识别最新 Release 跳转地址"))?;
    let Some(tag_name) = extract_tag_from_release_url(&final_url) else {
        return Ok(None);
    };
    if !is_newer_version(current_version, &tag_name) {
        return Ok(None);
    }
    let version = tag_name.trim_start_matches(['v', 'V']).to_string();
    let asset_name = target_asset_name().to_string();
    Ok(Some(ReleaseInfo {
        asset_url: format!(
            "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{tag_name}/{asset_name}"
        ),
        checksums_url: format!(
            "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{tag_name}/{CHECKSUMS_ASSET_NAME}"
        ),
        release_url: format!(
            "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/tag/{tag_name}"
        ),
        version,
        tag_name,
        asset_name,
        asset_size: None,
        summary: None,
    }))
}

fn parse_github_release_json(
    raw: &str,
    current_version: &str,
    expected_asset: &str,
) -> Result<Option<ReleaseInfo>> {
    let val: serde_json::Value =
        serde_json::from_str(raw).context("解析 GitHub Release JSON 失败")?;
    if val.get("draft").and_then(|v| v.as_bool()).unwrap_or(false)
        || val
            .get("prerelease")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        return Ok(None);
    }

    let tag_name = val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Release 元数据缺少 tag_name"))?
        .trim()
        .to_string();

    if !is_newer_version(current_version, &tag_name) {
        return Ok(None);
    }

    let assets = val
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("Release 元数据缺少 assets 列表"))?;

    let mut asset_url: Option<String> = None;
    let mut asset_size: Option<u64> = None;
    let mut checksums_url: Option<String> = None;

    for asset in assets {
        let Some(name) = asset.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str()) else {
            continue;
        };
        if name.eq_ignore_ascii_case(expected_asset) {
            asset_url = Some(url.to_string());
            asset_size = asset.get("size").and_then(|v| v.as_u64());
        } else if name.eq_ignore_ascii_case(CHECKSUMS_ASSET_NAME) {
            checksums_url = Some(url.to_string());
        }
    }

    let asset_url = asset_url
        .ok_or_else(|| anyhow!("新版本 {tag_name} 尚未包含当前架构资产 {expected_asset}"))?;
    let checksums_url = checksums_url
        .ok_or_else(|| anyhow!("新版本 {tag_name} 缺少 {CHECKSUMS_ASSET_NAME} 校验文件"))?;

    if !is_trusted_github_https_url(&asset_url) || !is_trusted_github_https_url(&checksums_url) {
        bail!("Release 资产链接未指向受信任的 GitHub HTTPS 域名");
    }

    let release_url = val
        .get("html_url")
        .and_then(|v| v.as_str())
        .filter(|u| is_trusted_github_https_url(u))
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!("https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/tag/{tag_name}")
        });
    let summary = val
        .get("body")
        .and_then(|v| v.as_str())
        .and_then(extract_release_summary);

    let version = tag_name.trim_start_matches(['v', 'V']).to_string();
    Ok(Some(ReleaseInfo {
        version,
        tag_name,
        asset_name: expected_asset.to_string(),
        asset_url,
        asset_size,
        checksums_url,
        release_url,
        summary,
    }))
}

// ============================================================================
// 流式下载、单遍 SHA-256 校验与同目录暂存
// ============================================================================

pub fn download_and_stage_update(
    release: &ReleaseInfo,
    progress: &UpdateProgress,
) -> Result<UpdateDownloadOutcome> {
    progress.stage.store(STAGE_DOWNLOADING, Ordering::Relaxed);
    progress.downloaded_bytes.store(0, Ordering::Relaxed);
    if let Some(sz) = release.asset_size {
        progress.total_bytes.store(sz, Ordering::Relaxed);
    }

    // 1. 下载并解析 SHA256SUMS.txt（强制完整性校验）
    let sums_resp = send_https_request("GET", &release.checksums_url, None)
        .context("下载 SHA256SUMS.txt 失败")?;
    if sums_resp.status_code != 200 {
        bail!(
            "无法下载校验文件 SHA256SUMS.txt（HTTP {}）",
            sums_resp.status_code
        );
    }
    let sums_bytes = read_response_bytes(sums_resp.request.as_ptr(), MAX_CHECKSUMS_BODY_BYTES)?;
    let sums_text = String::from_utf8_lossy(&sums_bytes);
    let expected_sha256 = parse_sha256sums(&sums_text, &release.asset_name)
        .ok_or_else(|| anyhow!("SHA256SUMS.txt 中未找到 {} 的校验值", release.asset_name))?;

    if progress.is_cancelled() {
        bail!("已取消更新下载");
    }

    // 2. 流式下载新版本 .exe 到临时目录并同步计算 SHA-256
    let temp_dir = std::env::temp_dir().join("win-audio-recorder");
    std::fs::create_dir_all(&temp_dir).context("创建更新临时目录失败")?;
    let part_path = temp_dir.join(format!(
        "update_{}_{}.exe.part",
        release.version,
        std::process::id()
    ));

    let dl_result = (|| -> Result<String> {
        let resp = send_https_request("GET", &release.asset_url, None)
            .context("连接安装包下载地址失败")?;
        if resp.status_code != 200 {
            bail!("下载新版本失败（HTTP {}）", resp.status_code);
        }
        if let Some(len) = resp.content_length {
            progress.total_bytes.store(len, Ordering::Relaxed);
        }

        let mut file = File::create(&part_path).context("创建更新暂存文件失败")?;
        let mut hasher = Sha256::new();
        let mut chunk = vec![0u8; DOWNLOAD_CHUNK_SIZE];
        let mut total_read: u64 = 0;
        let mut header_magic = [0u8; 2];
        let mut magic_filled = 0usize;

        loop {
            if progress.is_cancelled() {
                bail!("已取消更新下载");
            }
            let mut read_len: u32 = 0;
            unsafe {
                WinHttpReadData(
                    resp.request.as_ptr(),
                    chunk.as_mut_ptr().cast(),
                    chunk.len() as u32,
                    &mut read_len,
                )
                .context("下载数据包中断")?;
            }
            if read_len == 0 {
                break;
            }
            let slice = &chunk[..read_len as usize];
            if magic_filled < 2 {
                let take = (2 - magic_filled).min(slice.len());
                header_magic[magic_filled..magic_filled + take].copy_from_slice(&slice[..take]);
                magic_filled += take;
            }
            file.write_all(slice).context("写入更新暂存文件失败")?;
            hasher.update(slice);
            total_read += slice.len() as u64;
            progress
                .downloaded_bytes
                .store(total_read, Ordering::Relaxed);
        }
        file.flush().context("刷盘更新暂存文件失败")?;

        progress.stage.store(STAGE_VERIFYING, Ordering::Relaxed);

        if total_read == 0 || magic_filled < 2 || &header_magic != b"MZ" {
            bail!("下载的安装包不是有效的 Windows 可执行文件");
        }
        if let Some(expected_len) = resp.content_length
            && total_read != expected_len
        {
            bail!(
                "安装包下载不完整（预期 {expected_len} 字节，实际 {total_read} 字节）"
            );
        }

        let digest = hasher.finalize();
        let actual_hex = to_lower_hex(&digest);
        Ok(actual_hex)
    })();

    let actual_sha256 = match dl_result {
        Ok(hex) => hex,
        Err(err) => {
            let _ = std::fs::remove_file(&part_path);
            return Err(err);
        }
    };

    if actual_sha256 != expected_sha256 {
        let _ = std::fs::remove_file(&part_path);
        bail!("新版本 SHA-256 完整性校验未通过，已放弃更新");
    }

    // 3. 复制到当前可执行文件同目录的 `.new` 文件，提前暴露权限问题
    let current_exe = std::env::current_exe().context("获取当前可执行文件路径失败")?;
    let staged_new = sidecar_path(&current_exe, "new");

    match stage_verified_file(&part_path, &staged_new) {
        Ok(()) => Ok(UpdateDownloadOutcome::Staged {
            staged_path: staged_new,
        }),
        Err(err) if is_permission_denied(&err) => {
            let fallback_path = temp_dir.join(format!(
                "win-audio-recorder-gui-v{}.exe",
                release.version
            ));
            let _ = std::fs::remove_file(&fallback_path);
            if std::fs::rename(&part_path, &fallback_path).is_err() {
                std::fs::copy(&part_path, &fallback_path)
                    .context("保存已校验安装包到临时目录失败")?;
                let _ = std::fs::remove_file(&part_path);
            }
            Ok(UpdateDownloadOutcome::FallbackSaved {
                temp_file: fallback_path,
                reason: "当前程序目录无写入权限，已将通过 SHA-256 校验的新版本保存至临时目录，可打开目录手动替换。".to_string(),
            })
        }
        Err(err) => {
            let _ = std::fs::remove_file(&part_path);
            Err(err).context("准备同目录更新文件失败")
        }
    }
}

fn to_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn sidecar_path(exe_path: &Path, suffix: &str) -> PathBuf {
    let mut os = exe_path.as_os_str().to_os_string();
    os.push(".");
    os.push(suffix);
    PathBuf::from(os)
}

fn is_permission_denied(err: &std::io::Error) -> bool {
    err.kind() == ErrorKind::PermissionDenied || err.raw_os_error() == Some(5)
}

fn stage_verified_file(part_path: &Path, staged_new: &Path) -> std::io::Result<()> {
    let _ = std::fs::remove_file(staged_new);
    if std::fs::rename(part_path, staged_new).is_ok() {
        return Ok(());
    }
    if let Err(err) = std::fs::copy(part_path, staged_new) {
        let _ = std::fs::remove_file(staged_new);
        return Err(err);
    }
    let _ = std::fs::remove_file(part_path);
    Ok(())
}

// ============================================================================
// NTFS 原地原子重命名交换与旧版 `.old` 后台清理
// ============================================================================

/// 将当前运行中的 `.exe` 重命名为 `.exe.old`，再将已校验的 `.exe.new` 替换为原路径。
/// 任一步失败均尝试回滚，避免留下空壳路径。
pub fn swap_executable_in_place(current_exe: &Path, staged_new: &Path) -> Result<PathBuf> {
    if !staged_new.exists() {
        bail!("待替换的新版本暂存文件不存在，请重新下载");
    }
    let old_path = sidecar_path(current_exe, "old");
    if old_path.exists() {
        let _ = std::fs::remove_file(&old_path);
    }

    std::fs::rename(current_exe, &old_path)
        .with_context(|| format!("备份当前程序至 {} 失败", old_path.display()))?;

    if let Err(err) = std::fs::rename(staged_new, current_exe) {
        let _ = std::fs::rename(&old_path, current_exe);
        return Err(err)
            .with_context(|| format!("替换新版本至 {} 失败（已回滚旧版本）", current_exe.display()));
    }

    Ok(old_path)
}

/// 仅在启动新进程失败时尽力将 `.old` 回滚到原 `.exe` 路径。
pub fn rollback_executable_swap(current_exe: &Path, old_exe: &Path) {
    if !old_exe.exists() {
        return;
    }
    let failed_new = sidecar_path(current_exe, "failed");
    let _ = std::fs::remove_file(&failed_new);
    if std::fs::rename(current_exe, &failed_new).is_ok() {
        if std::fs::rename(old_exe, current_exe).is_ok() {
            let _ = std::fs::remove_file(&failed_new);
        } else {
            let _ = std::fs::rename(&failed_new, current_exe);
        }
    }
}

/// 信任边界校验：仅允许删除与当前 `.exe` 位于同一目录且文件名以 `.old` 结尾的备份文件。
pub fn is_safe_old_cleanup_target(current_exe: &Path, candidate: &Path) -> bool {
    let Some(cur_dir) = current_exe.parent() else {
        return false;
    };
    let Some(cand_dir) = candidate.parent() else {
        return false;
    };
    let Some(name) = candidate.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let expected_name = sidecar_path(current_exe, "old");
    let Some(expected_file_name) = expected_name.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    cur_dir == cand_dir && name.eq_ignore_ascii_case(expected_file_name)
}

/// 启动后在后台线程清理上一次更新遗留的 `.exe.old` 文件（等待旧进程彻底退出释放文件锁）。
pub fn spawn_cleanup_old_thread(explicit_old: Option<PathBuf>) {
    let Ok(current_exe) = std::env::current_exe() else {
        return;
    };
    let target = explicit_old
        .filter(|p| is_safe_old_cleanup_target(&current_exe, p))
        .unwrap_or_else(|| sidecar_path(&current_exe, "old"));

    if !target.exists() {
        return;
    }

    let _ = std::thread::Builder::new()
        .name("war-cleanup-old".into())
        .spawn(move || {
            for _ in 0..20 {
                match std::fs::remove_file(&target) {
                    Ok(()) => break,
                    Err(err) if err.kind() == ErrorKind::NotFound => break,
                    Err(_) => std::thread::sleep(Duration::from_millis(250)),
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_semver_parsing_and_comparison() {
        assert_eq!(parse_semver("1.2.1"), Some((1, 2, 1)));
        assert_eq!(parse_semver("v1.10.0"), Some((1, 10, 0)));
        assert_eq!(parse_semver("V2.0.0"), Some((2, 0, 0)));
        assert_eq!(parse_semver("v1.3.0-rc1"), None);
        assert_eq!(parse_semver("v1.3"), None);
        assert_eq!(parse_semver("not-a-ver"), None);

        assert!(is_newer_version("1.2.1", "v1.2.2"));
        assert!(is_newer_version("1.2.1", "v1.10.0"));
        assert!(is_newer_version("1.2.1", "v2.0.0"));
        assert!(!is_newer_version("1.2.1", "v1.2.1"));
        assert!(!is_newer_version("1.2.1", "v1.2.0"));
        assert!(!is_newer_version("1.2.1", "v1.3.0-beta.1"));
    }

    #[test]
    fn test_parse_sha256sums_with_bom_and_spaces() {
        let hash_x64 = "a".repeat(64);
        let hash_arm64 = "B".repeat(64);
        let content = format!(
            "\u{feff}# generated by CI\n{hash_x64}  win-audio-recorder-gui-win-x64.exe\n{hash_arm64} *win-audio-recorder-gui-win-arm64.exe\nshort_invalid  other.exe\n"
        );

        assert_eq!(
            parse_sha256sums(&content, "win-audio-recorder-gui-win-x64.exe"),
            Some(hash_x64)
        );
        assert_eq!(
            parse_sha256sums(&content, "win-audio-recorder-gui-win-arm64.exe"),
            Some("b".repeat(64))
        );
        assert_eq!(parse_sha256sums(&content, "other.exe"), None);
        assert_eq!(parse_sha256sums(&content, "missing.exe"), None);
    }

    #[test]
    fn test_extract_release_summary_and_tag_url() {
        let body = "## What's Changed\n\n- **新增** 自动检查更新与 `SHA-256` 校验\n- 修复托盘菜单\n\n**Full Changelog**: https://github.com/a/b/compare/v1.2.0...v1.3.0";
        assert_eq!(
            extract_release_summary(body).as_deref(),
            Some("新增 自动检查更新与 SHA-256 校验")
        );
        assert_eq!(
            extract_release_summary("## Title\n\n**Full Changelog**: https://example.com"),
            None
        );

        assert_eq!(
            extract_tag_from_release_url(
                "https://github.com/saladfinger123/win-audio-recorder/releases/tag/v1.3.0"
            )
            .as_deref(),
            Some("v1.3.0")
        );
        assert_eq!(
            extract_tag_from_release_url(
                "https://github.com/saladfinger123/win-audio-recorder/releases/tag/v1.3.0?foo=1"
            )
            .as_deref(),
            Some("v1.3.0")
        );
        assert_eq!(
            extract_tag_from_release_url(
                "https://github.com/saladfinger123/win-audio-recorder/releases"
            ),
            None
        );
    }

    #[test]
    fn test_parse_github_release_json() {
        let sample = r###"{
            "tag_name": "v1.3.0",
            "html_url": "https://github.com/saladfinger123/win-audio-recorder/releases/tag/v1.3.0",
            "draft": false,
            "prerelease": false,
            "body": "## Highlights\n- 新增自动更新提醒与一键升级",
            "assets": [
                {
                    "name": "win-audio-recorder-gui-win-x64.exe",
                    "size": 9876543,
                    "browser_download_url": "https://github.com/saladfinger123/win-audio-recorder/releases/download/v1.3.0/win-audio-recorder-gui-win-x64.exe"
                },
                {
                    "name": "SHA256SUMS.txt",
                    "size": 320,
                    "browser_download_url": "https://github.com/saladfinger123/win-audio-recorder/releases/download/v1.3.0/SHA256SUMS.txt"
                }
            ]
        }"###;

        let info = parse_github_release_json(sample, "1.2.1", "win-audio-recorder-gui-win-x64.exe")
            .unwrap()
            .expect("expected newer release");
        assert_eq!(info.version, "1.3.0");
        assert_eq!(info.asset_size, Some(9_876_543));
        assert_eq!(
            info.summary.as_deref(),
            Some("新增自动更新提醒与一键升级")
        );

        assert!(
            parse_github_release_json(sample, "1.3.0", "win-audio-recorder-gui-win-x64.exe")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn test_swap_executable_in_place_and_rollback() {
        let dir = std::env::temp_dir().join(format!("war_swap_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cur = dir.join("app.exe");
        let new_file = sidecar_path(&cur, "new");
        std::fs::write(&cur, b"old-binary").unwrap();
        std::fs::write(&new_file, b"new-binary").unwrap();

        let old_path = swap_executable_in_place(&cur, &new_file).unwrap();
        assert_eq!(std::fs::read(&cur).unwrap(), b"new-binary");
        assert_eq!(std::fs::read(&old_path).unwrap(), b"old-binary");
        assert!(!new_file.exists());

        rollback_executable_swap(&cur, &old_path);
        assert_eq!(std::fs::read(&cur).unwrap(), b"old-binary");
        assert!(!old_path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_is_safe_old_cleanup_target() {
        let cur = PathBuf::from(r"C:\Tools\win-audio-recorder-gui.exe");
        assert!(is_safe_old_cleanup_target(
            &cur,
            Path::new(r"C:\Tools\win-audio-recorder-gui.exe.old")
        ));
        assert!(!is_safe_old_cleanup_target(
            &cur,
            Path::new(r"C:\Tools\other.exe.old")
        ));
        assert!(!is_safe_old_cleanup_target(
            &cur,
            Path::new(r"C:\Windows\win-audio-recorder-gui.exe.old")
        ));
        assert!(!is_safe_old_cleanup_target(
            &cur,
            Path::new(r"C:\Tools\win-audio-recorder-gui.exe")
        ));
    }

    #[test]
    fn test_https_url_parsing_and_trust_boundary() {
        assert!(is_trusted_github_https_url(LATEST_API_URL));
        assert!(is_trusted_github_https_url(
            "https://objects.githubusercontent.com/github-production-release-asset/foo"
        ));
        assert!(!is_trusted_github_https_url(
            "http://github.com/saladfinger123/win-audio-recorder"
        ));
        assert!(!is_trusted_github_https_url(
            "https://evil-github.com/foo.exe"
        ));
    }

    #[test]
    #[ignore = "需要外网访问 GitHub Releases 的联机冒烟验证"]
    fn test_live_winhttp_github_check_and_checksums() {
        let info = check_latest_release("0.0.1")
            .expect("WinHTTP 检查 GitHub latest release 失败")
            .expect("预期至少存在一个正式版 Release");
        assert!(parse_semver(&info.version).is_some());
        assert_eq!(info.asset_name, target_asset_name());

        let resp = send_https_request("GET", &info.checksums_url, None)
            .expect("WinHTTP 下载 SHA256SUMS.txt 失败");
        assert_eq!(resp.status_code, 200);
        let bytes = read_response_bytes(resp.request.as_ptr(), MAX_CHECKSUMS_BODY_BYTES).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        let sha = parse_sha256sums(&text, &info.asset_name)
            .expect("SHA256SUMS.txt 中未解析到当前架构哈希");
        println!(
            "Live WinHTTP OK: {} -> {} (sha256={})",
            info.tag_name, info.asset_name, sha
        );
    }
}
