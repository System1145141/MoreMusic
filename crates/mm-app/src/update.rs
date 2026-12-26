//! GitHub Releases update check (M6-08).
//!
//! Pure JSON parsing, semver comparison and formatting are kept separate from
//! the single HTTP entry point so they are unit-testable without network access.
//! No download or self-replacement is performed.

use std::io::Read;
use std::time::Duration;

use serde::Deserialize;

/// Exit code when the running build is up to date (or newer than the release).
pub(crate) const EXIT_UP_TO_DATE: u8 = 0;
/// Exit code when a newer release is available.
pub(crate) const EXIT_UPDATE_AVAILABLE: u8 = 10;
/// Exit code when the update check failed (network, HTTP or parse error).
pub(crate) const EXIT_CHECK_FAILED: u8 = 1;

const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/System1145141/MoreMusic/releases/latest";
/// Maximum number of Unicode scalar values of changelog kept in messages.
const MAX_CHANGELOG_CHARS: usize = 1500;
/// Refuse to buffer an unreasonably large API response (2 MiB).
const MAX_RELEASE_BYTES: u64 = 2 * 1024 * 1024;

/// One published GitHub release.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReleaseInfo {
    pub tag_name: String,
    pub version: semver::Version,
    pub html_url: String,
    pub name: String,
    pub body: String,
}

/// Result of comparing the running version against a release.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum UpdateStatus {
    UpToDate { current: String, latest: String },
    UpdateAvailable(ReleaseInfo),
}

#[derive(Debug, Deserialize)]
struct RawRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

fn short_label(text: &str) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(60).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Parse a GitHub `/releases/latest` JSON payload.
///
/// Drafts and prereleases are rejected defensively: `/releases/latest` is
/// documented to return only the latest non-prerelease, non-draft release, and
/// silently prompting for a prerelease would surprise stable users.
pub(crate) fn parse_latest_release(json: &str) -> Result<ReleaseInfo, String> {
    let raw: RawRelease =
        serde_json::from_str(json).map_err(|e| format!("无法解析 Release 数据：{e}"))?;
    if raw.draft {
        return Err("跳过草稿 Release（draft=true）".to_string());
    }
    if raw.prerelease {
        return Err("跳过预发布 Release（prerelease=true）".to_string());
    }
    let tag = raw.tag_name.trim();
    if tag.is_empty() {
        return Err("Release 缺少 tag_name".to_string());
    }
    let stripped = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
    let version = semver::Version::parse(stripped).map_err(|e| {
        format!(
            "Release 标签 '{}' 不是有效的语义版本：{e}",
            short_label(tag)
        )
    })?;

    let url = url::Url::parse(raw.html_url.trim())
        .map_err(|_| "Release html_url 不是有效的 URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("Release html_url 必须是 http(s) 链接".to_string());
    }

    let name = raw
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(tag)
        .to_string();

    Ok(ReleaseInfo {
        tag_name: tag.to_string(),
        version,
        html_url: url.to_string(),
        name,
        body: raw.body.unwrap_or_default(),
    })
}

/// Compare `current_version` (with or without leading `v`) against `release`.
///
/// Build metadata (`+build`) is ignored by semver precedence. A running build
/// that is newer than the latest release (e.g. a local dev build) is treated as
/// `UpToDate` so we never prompt a downgrade.
pub(crate) fn evaluate_update(
    current_version: &str,
    release: &ReleaseInfo,
) -> Result<UpdateStatus, String> {
    let current_clean = current_version
        .trim()
        .strip_prefix(['v', 'V'])
        .unwrap_or(current_version.trim());
    let current = semver::Version::parse(current_clean)
        .map_err(|e| format!("当前版本 '{current_clean}' 不是有效的语义版本：{e}"))?;
    if release.version.cmp_precedence(&current) == std::cmp::Ordering::Greater {
        Ok(UpdateStatus::UpdateAvailable(release.clone()))
    } else {
        Ok(UpdateStatus::UpToDate {
            current: current_clean.to_string(),
            latest: release.version.to_string(),
        })
    }
}

fn describe_http_status(status: u16) -> String {
    match status {
        403 | 429 => format!(
            "GitHub API 访问受限（HTTP {status}，可能触发频率限制），请稍后重试或在设置中配置代理"
        ),
        404 => "GitHub 上暂未找到正式版 Release（HTTP 404）".to_string(),
        s if s >= 500 => format!("GitHub 服务器暂时不可用（HTTP {s}），请稍后重试"),
        s => format!("GitHub 返回了非预期状态码（HTTP {s}）"),
    }
}

fn describe_transport_error(err: &ureq::Error) -> String {
    match err {
        ureq::Error::Timeout(_) => "连接 GitHub 超时（请检查网络连接或配置代理）".to_string(),
        ureq::Error::HostNotFound => "无法解析 GitHub 域名（请检查网络或 DNS 设置）".to_string(),
        ureq::Error::ConnectionFailed | ureq::Error::Io(_) => {
            "无法连接 GitHub（网络不通或连接被拒绝，可尝试配置代理）".to_string()
        }
        ureq::Error::StatusCode(code) => describe_http_status(*code),
        other => {
            // ureq's Display never includes the proxy URL (and proxy credentials),
            // only the target URL / protocol failure; keep it bounded regardless.
            format!("网络请求失败：{}", short_label(&other.to_string()))
        }
    }
}

/// Query GitHub for the latest release and compare it with `current_version`.
///
/// Respects the configured HTTP proxy (mirroring `StreamCache::with_provider`)
/// and clamps the global timeout to `3..=60` seconds. Never prints the proxy
/// string because it may embed credentials. Failures are returned as `Err`
/// strings so callers (startup / background button) never crash or break.
pub(crate) fn check_latest(
    current_version: &str,
    proxy: Option<&str>,
    timeout_secs: u64,
) -> Result<UpdateStatus, String> {
    let timeout = Duration::from_secs(timeout_secs.clamp(3, 60));
    let mut builder = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .user_agent(format!("MoreMusic/{current_version}"))
        .timeout_global(Some(timeout));

    if let Some(proxy) = proxy.map(str::trim).filter(|p| !p.is_empty()) {
        match ureq::Proxy::new(proxy) {
            Ok(parsed) => builder = builder.proxy(Some(parsed)),
            // Do not include or log the proxy URL itself: it may embed user:password.
            Err(_) => tracing::warn!("ignoring invalid proxy for update check"),
        }
    }

    let agent: ureq::Agent = builder.build().into();
    let mut response = agent
        .get(LATEST_RELEASE_URL)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| describe_transport_error(&e))?;

    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(describe_http_status(status));
    }

    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_RELEASE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取更新响应失败：{e}"))?;
    if bytes.len() as u64 > MAX_RELEASE_BYTES {
        return Err("更新检查响应体积异常过大，已放弃解析".to_string());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "更新响应不是有效的 UTF-8".to_string())?;
    let release = parse_latest_release(text)?;
    evaluate_update(current_version, &release)
}

/// Human-readable Chinese summary (version, release URL and bounded changelog).
pub(crate) fn format_update_message(status: &UpdateStatus) -> String {
    match status {
        UpdateStatus::UpToDate { current, .. } => {
            format!(
                "当前已是最新版本（v{}）",
                current.trim_start_matches(['v', 'V'])
            )
        }
        UpdateStatus::UpdateAvailable(release) => {
            let mut out = format!(
                "发现新版本 {}（标签 {}）\n发布页面：{}\n",
                release.name, release.tag_name, release.html_url
            );
            let notes = release.body.trim();
            if !notes.is_empty() {
                let mut chars = notes.chars();
                let head: String = chars.by_ref().take(MAX_CHANGELOG_CHARS).collect();
                let truncated = chars.next().is_some();
                out.push_str("更新日志：\n");
                out.push_str(&head);
                if truncated {
                    out.push('…');
                }
                out.push('\n');
            }
            out
        }
    }
}

/// Map an update result to the documented `--check-update` exit code.
///
/// Note: CLI syntax errors are handled before this and exit with code `2`.
pub(crate) fn exit_code_u8(result: &Result<UpdateStatus, String>) -> u8 {
    match result {
        Ok(UpdateStatus::UpToDate { .. }) => EXIT_UP_TO_DATE,
        Ok(UpdateStatus::UpdateAvailable(_)) => EXIT_UPDATE_AVAILABLE,
        Err(_) => EXIT_CHECK_FAILED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LATEST_0_6_1: &str = include_str!("../../../fixtures/update/latest-0.6.1.json");
    const PLAIN_TAG: &str = include_str!("../../../fixtures/update/latest-plain-tag.json");
    const DRAFT: &str = include_str!("../../../fixtures/update/draft-release.json");
    const PRERELEASE: &str = include_str!("../../../fixtures/update/prerelease-release.json");

    #[test]
    fn parses_v_prefixed_release_fixture() {
        let info = parse_latest_release(LATEST_0_6_1).unwrap();
        assert_eq!(info.tag_name, "v0.6.1");
        assert_eq!(info.version, semver::Version::new(0, 6, 1));
        assert_eq!(
            info.html_url,
            "https://github.com/System1145141/MoreMusic/releases/tag/v0.6.1"
        );
        assert_eq!(info.name, "MoreMusic v0.6.1");
        assert!(info.body.contains("DLNA"));
    }

    #[test]
    fn plain_semver_tag_defaults_name_and_body() {
        let info = parse_latest_release(PLAIN_TAG).unwrap();
        assert_eq!(info.version, semver::Version::new(0, 6, 0));
        assert_eq!(info.name, "0.6.0");
        assert_eq!(info.body, "");
    }

    #[test]
    fn rejects_draft_and_prerelease_releases() {
        assert!(parse_latest_release(DRAFT).unwrap_err().contains("草稿"));
        assert!(
            parse_latest_release(PRERELEASE)
                .unwrap_err()
                .contains("预发布")
        );
    }

    #[test]
    fn rejects_bad_tag_and_non_http_url() {
        let bad_tag = r#"{"tag_name":"latest-nightly","html_url":"https://github.com/x/y"}"#;
        assert!(
            parse_latest_release(bad_tag)
                .unwrap_err()
                .contains("语义版本")
        );

        let missing_tag = r#"{"tag_name":"  ","html_url":"https://github.com/x/y"}"#;
        assert!(parse_latest_release(missing_tag).is_err());

        let file_url = r#"{"tag_name":"v1.0.0","html_url":"file:///etc/passwd"}"#;
        assert!(
            parse_latest_release(file_url)
                .unwrap_err()
                .contains("http(s)")
        );

        let ftp_url = r#"{"tag_name":"v1.0.0","html_url":"ftp://example.com/a"}"#;
        assert!(parse_latest_release(ftp_url).is_err());

        let not_json = r#"<html>rate limit</html>"#;
        assert!(parse_latest_release(not_json).is_err());
    }

    #[test]
    fn long_malicious_tag_is_not_echoed_whole_in_errors() {
        let huge = "x".repeat(10_000);
        let json = format!(r#"{{"tag_name":"{huge}","html_url":"https://example.com"}}"#);
        let err = parse_latest_release(&json).unwrap_err();
        assert!(err.len() < 500, "error too long: {}", err.len());
    }

    #[test]
    fn semver_precedence_handles_prereleases_v_prefix_and_build_metadata() {
        let info = |tag: &str| {
            parse_latest_release(&format!(
            r#"{{"tag_name":"{tag}","html_url":"https://github.com/System1145141/MoreMusic/releases/tag/x"}}"#
        )).unwrap()
        };

        // Current 0.6.0-alpha.1 < release 0.6.0 -> update available.
        let rel = info("v0.6.0");
        let status = evaluate_update("0.6.0-alpha.1", &rel).unwrap();
        assert!(matches!(status, UpdateStatus::UpdateAvailable(_)));

        // v0.6.0 == 0.6.0 (build metadata ignored too).
        let cur_eq = evaluate_update("v0.6.0", &info("0.6.0+build.1")).unwrap();
        assert_eq!(
            cur_eq,
            UpdateStatus::UpToDate {
                current: "0.6.0".into(),
                latest: "0.6.0+build.1".into()
            }
        );
        let plain_eq = evaluate_update("v0.6.0", &info("v0.6.0")).unwrap();
        assert_eq!(
            plain_eq,
            UpdateStatus::UpToDate {
                current: "0.6.0".into(),
                latest: "0.6.0".into()
            }
        );
        let build_eq = evaluate_update("0.6.0+local.42", &info("v0.6.0")).unwrap();
        assert!(matches!(build_eq, UpdateStatus::UpToDate { .. }));

        // Local dev build newer than latest release: no downgrade prompt.
        let ahead = evaluate_update("0.6.1-dev.1", &info("v0.6.0")).unwrap();
        assert!(matches!(ahead, UpdateStatus::UpToDate { .. }));

        // Invalid current version reports error.
        assert!(evaluate_update("not-a-version", &rel).is_err());
    }

    #[test]
    fn formats_up_to_date_and_update_messages() {
        let up = UpdateStatus::UpToDate {
            current: "0.6.0".into(),
            latest: "0.6.0".into(),
        };
        assert_eq!(format_update_message(&up), "当前已是最新版本（v0.6.0）");

        let rel = parse_latest_release(LATEST_0_6_1).unwrap();
        let msg = format_update_message(&UpdateStatus::UpdateAvailable(rel));
        assert!(msg.contains("v0.6.1"));
        assert!(msg.contains("https://github.com/System1145141/MoreMusic/releases/tag/v0.6.1"));
        assert!(msg.contains("更新日志"));
        assert!(msg.contains("DLNA"));
    }

    #[test]
    fn changelog_truncation_is_multibyte_safe() {
        // 3-byte UTF-8 characters force cuts across byte boundaries unless we slice by chars.
        let body = "测".repeat(MAX_CHANGELOG_CHARS + 100);
        let rel = ReleaseInfo {
            tag_name: "v1.0.0".into(),
            version: semver::Version::new(1, 0, 0),
            html_url: "https://github.com/System1145141/MoreMusic/releases".into(),
            name: "测试".into(),
            body: body.clone(),
        };
        let msg = format_update_message(&UpdateStatus::UpdateAvailable(rel));
        assert!(msg.ends_with("…\n"), "expected ellipsis ending");
        let notes = msg.split("更新日志：\n").nth(1).unwrap();
        assert_eq!(
            notes.trim_end_matches(['…', '\n']).chars().count(),
            MAX_CHANGELOG_CHARS
        );
    }

    #[test]
    fn http_status_messages_and_exit_codes() {
        assert!(describe_http_status(403).contains("HTTP 403"));
        assert!(describe_http_status(429).contains("HTTP 429"));
        assert!(describe_http_status(404).contains("404"));
        assert!(describe_http_status(500).contains("500"));

        let rel = parse_latest_release(LATEST_0_6_1).unwrap();
        assert_eq!(
            exit_code_u8(&Ok(UpdateStatus::UpToDate {
                current: "0.6.1".into(),
                latest: "0.6.1".into()
            })),
            0
        );
        assert_eq!(exit_code_u8(&Ok(UpdateStatus::UpdateAvailable(rel))), 10);
        assert_eq!(exit_code_u8(&Err("offline".to_string())), 1);
    }
}
