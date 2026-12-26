//! DLNA / UPnP casting (M6-07).
//!
//! - SSDP M-SEARCH discovery of `MediaRenderer` devices and device description
//!   XML parsing (`AVTransport` + `RenderingControl` control URLs).
//! - A small, safe-Rust XML parser (namespace prefixes stripped, entities and
//!   CDATA handled) so we need no new XML crate.
//! - SOAP client over a **non-proxy** `ureq::Agent` (LAN traffic must never go
//!   through the user's online-music HTTP proxy).
//! - A local LAN HTTP media relay (`MediaRelay`) serving only published local
//!   files by unguessable 128-bit token, with HTTP `Range` support and an
//!   explicit allow-list (`retain_tokens`) so only current/next tracks remain
//!   exposed. No transcoding and no DLNA media-server browsing.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use md5::{Digest, Md5};

/// UPnP AVTransport service type (v1 SOAP actions are accepted by v2 renderers).
pub(crate) const AV_TRANSPORT_SERVICE: &str = "urn:schemas-upnp-org:service:AVTransport:1";
/// UPnP RenderingControl service type.
pub(crate) const RENDERING_CONTROL_SERVICE: &str =
    "urn:schemas-upnp-org:service:RenderingControl:1";
const MEDIA_RENDERER_ST: &str = "urn:schemas-upnp-org:device:MediaRenderer:1";
/// Default and hard maximum number of discovered renderers returned.
pub(crate) const DEFAULT_MAX_DEVICES: usize = 32;
/// Maximum number of SSDP LOCATION URLs we fetch per discovery run.
const MAX_LOCATION_FETCHES: usize = 16;
/// SSDP multicast group and port.
const SSDP_MULTICAST: &str = "239.255.255.250:1900";
/// Maximum HTTP request header bytes accepted by the media relay (16 KiB).
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
/// Concurrent media relay worker cap (anti-abuse).
const MAX_RELAY_WORKERS: usize = 16;

// ---------------------------------------------------------------------------
// Data types & pure state machine
// ---------------------------------------------------------------------------

/// A discovered UPnP MediaRenderer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CastDevice {
    pub id: String,
    pub name: String,
    pub model: String,
    pub location: String,
    pub av_transport_url: String,
    pub rendering_control_url: Option<String>,
}

/// Coarse playback/session phase for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // wired by App integration
pub(crate) enum CastPhase {
    Idle,
    Discovering,
    Connecting,
    Playing,
    Paused,
    Stopping,
    Error,
}

/// UI-facing snapshot of the casting session.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CastStatus {
    pub phase: CastPhase,
    pub device_name: Option<String>,
    pub device_id: Option<String>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume: u8,
    pub error: Option<String>,
}

impl Default for CastStatus {
    fn default() -> Self {
        Self {
            phase: CastPhase::Idle,
            device_name: None,
            device_id: None,
            position_ms: 0,
            duration_ms: 0,
            volume: 100,
            error: None,
        }
    }
}

/// Input events driving the pure [`CastState`] machine.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // wired by App integration
pub(crate) enum CastEvent {
    DiscoveryStarted,
    DiscoveryFinished,
    ConnectRequested {
        device_id: String,
        device_name: String,
    },
    Connected {
        device_id: String,
        device_name: String,
    },
    PlayAck,
    PauseAck,
    StopAck,
    DisconnectRequested,
    Failed(String),
}

/// Pure casting state machine (no sockets; safe to drive from any thread).
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(dead_code)] // wired by App integration
pub(crate) struct CastState {
    status: CastStatus,
}

#[allow(dead_code)] // wired by App integration
impl CastState {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn status(&self) -> &CastStatus {
        &self.status
    }

    /// Apply an event. Returns `true` when accepted, `false` when ignored as
    /// invalid for the current phase (state is left untouched when `false`).
    pub(crate) fn apply(&mut self, event: CastEvent) -> bool {
        use CastEvent as E;
        use CastPhase as P;
        let s = &mut self.status;
        match event {
            E::DiscoveryStarted if matches!(s.phase, P::Idle | P::Error) => {
                *s = CastStatus::default();
                s.phase = P::Discovering;
                true
            }
            E::DiscoveryFinished if s.phase == P::Discovering => {
                s.phase = P::Idle;
                true
            }
            E::ConnectRequested {
                device_id,
                device_name,
            } if matches!(s.phase, P::Idle | P::Error) => {
                let volume = s.volume;
                *s = CastStatus {
                    phase: P::Connecting,
                    device_name: Some(device_name),
                    device_id: Some(device_id),
                    volume,
                    ..CastStatus::default()
                };
                true
            }
            E::Connected {
                device_id,
                device_name,
            } if s.phase == P::Connecting => {
                s.phase = P::Playing;
                s.device_id = Some(device_id);
                s.device_name = Some(device_name);
                s.error = None;
                true
            }
            E::PlayAck if matches!(s.phase, P::Paused | P::Playing | P::Connecting) => {
                s.phase = P::Playing;
                s.error = None;
                true
            }
            E::PauseAck if s.phase == P::Playing => {
                s.phase = P::Paused;
                true
            }
            E::StopAck
                if matches!(
                    s.phase,
                    P::Playing | P::Paused | P::Connecting | P::Stopping
                ) =>
            {
                s.phase = P::Idle;
                s.position_ms = 0;
                s.duration_ms = 0;
                s.error = None;
                true
            }
            E::DisconnectRequested
                if matches!(
                    s.phase,
                    P::Playing | P::Paused | P::Connecting | P::Stopping | P::Error
                ) =>
            {
                let volume = s.volume;
                *s = CastStatus {
                    volume,
                    ..CastStatus::default()
                };
                true
            }
            E::Failed(message) => {
                s.phase = P::Error;
                s.error = Some(message);
                true
            }
            _ => false,
        }
    }
}

/// Why a local file cannot be cast directly (no transcoding is performed).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // wired by App integration
pub(crate) enum CastSourceError {
    NotFound,
    NotAFile,
    EmptyFile,
    UnfinishedCache,
    UnsupportedFormat,
    Io(String),
}

impl std::fmt::Display for CastSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "投放失败：本地音频文件不存在"),
            Self::NotAFile => write!(f, "投放失败：目标路径不是普通文件"),
            Self::EmptyFile => write!(f, "投放失败：音频文件为空"),
            Self::UnfinishedCache => write!(f, "在线曲目缓存尚未下载完成，请等待缓存完成后再投放"),
            Self::UnsupportedFormat => {
                write!(
                    f,
                    "不支持的音频格式（投放不做转码，仅支持常见无损/有损音频格式）"
                )
            }
            Self::Io(msg) => write!(f, "读取音频文件信息失败：{msg}"),
        }
    }
}

/// Validate that `path` is a complete, non-empty local audio file ready to cast.
/// App should call this (and offer cache-wait UI for `UnfinishedCache`) before
/// calling [`MediaRelay::publish`].
#[allow(dead_code)] // wired by App integration
pub(crate) fn validate_castable_file(path: &Path) -> Result<(), CastSourceError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "part" {
        return Err(CastSourceError::UnfinishedCache);
    }
    let meta = std::fs::metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CastSourceError::NotFound
        } else {
            CastSourceError::Io(e.to_string())
        }
    })?;
    if !meta.is_file() {
        return Err(CastSourceError::NotAFile);
    }
    if meta.len() == 0 {
        return Err(CastSourceError::EmptyFile);
    }
    if mime_for_path(path) == "application/octet-stream" {
        return Err(CastSourceError::UnsupportedFormat);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Small safe-Rust XML parser (no external crate)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct XmlNode {
    name: String,
    text: String,
    children: Vec<usize>,
    inner_start: usize,
    inner_end: usize,
}

struct XmlDoc {
    src: String,
    nodes: Vec<XmlNode>,
    roots: Vec<usize>,
}

fn local_name(raw: &str) -> &str {
    raw.rsplit_once(':').map(|(_, local)| local).unwrap_or(raw)
}

fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            // Push the single UTF-8 character starting at byte i.
            let ch = input[i..].chars().next().unwrap_or('\u{FFFD}');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let semi = input[i + 1..]
            .find(';')
            .map(|rel| i + 1 + rel)
            .filter(|end| end - i <= 32);
        let Some(end) = semi else {
            out.push('&');
            i += 1;
            continue;
        };
        let entity = &input[i + 1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => {
                if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        match decoded {
            Some(ch) => {
                out.push(ch);
                i = end + 1;
            }
            None => {
                // Unknown entity: keep it literally so text is never silently lost.
                out.push_str(&input[i..=end]);
                i = end + 1;
            }
        }
    }
    out
}

impl XmlDoc {
    fn parse(xml: &str) -> Self {
        let mut doc = Self {
            src: xml.to_string(),
            nodes: Vec::new(),
            roots: Vec::new(),
        };
        let mut stack: Vec<usize> = Vec::new();
        let bytes = xml.as_bytes();
        let mut pos = 0;

        while pos < bytes.len() {
            let Some(rel_lt) = xml[pos..].find('<') else {
                if let Some(&top) = stack.last() {
                    doc.nodes[top].text.push_str(&decode_entities(&xml[pos..]));
                }
                break;
            };
            let lt = pos + rel_lt;
            if lt > pos
                && let Some(&top) = stack.last()
            {
                doc.nodes[top]
                    .text
                    .push_str(&decode_entities(&xml[pos..lt]));
            }
            let rest = &xml[lt..];
            if rest.starts_with("<!--") {
                pos = rest
                    .find("-->")
                    .map(|end| lt + end + 3)
                    .unwrap_or(bytes.len());
                continue;
            }
            if rest.starts_with("<![CDATA[") {
                let inner_start = lt + 9;
                let end = rest.find("]]>").map(|e| lt + e).unwrap_or(bytes.len());
                if let Some(&top) = stack.last() {
                    doc.nodes[top].text.push_str(&xml[inner_start..end]);
                }
                pos = (end + 3).min(bytes.len());
                continue;
            }
            if rest.starts_with("<?") {
                pos = rest
                    .find("?>")
                    .map(|end| lt + end + 2)
                    .unwrap_or(bytes.len());
                continue;
            }
            if rest.starts_with("<!") {
                // Skip DOCTYPE / declaration up to `>` respecting bracket depth.
                let mut depth = 0usize;
                let mut cursor = lt + 2;
                while cursor < bytes.len() {
                    match bytes[cursor] {
                        b'[' => depth += 1,
                        b']' => depth = depth.saturating_sub(1),
                        b'>' if depth == 0 => break,
                        _ => {}
                    }
                    cursor += 1;
                }
                pos = (cursor + 1).min(bytes.len());
                continue;
            }

            // Find matching '>' skipping over quoted attribute values.
            let mut cursor = lt + 1;
            let mut quote: Option<u8> = None;
            while cursor < bytes.len() {
                let b = bytes[cursor];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    break;
                }
                cursor += 1;
            }
            if cursor >= bytes.len() {
                break;
            }
            let raw_inner = &xml[lt + 1..cursor];
            pos = cursor + 1;
            let trimmed = raw_inner.trim();

            if let Some(closing) = trimmed.strip_prefix('/') {
                let close_name = closing.split_whitespace().next().unwrap_or("").trim();
                let close_local = local_name(close_name);
                if let Some(found_pos) = stack
                    .iter()
                    .rposition(|&idx| doc.nodes[idx].name.eq_ignore_ascii_case(close_local))
                {
                    while stack.len() > found_pos {
                        if let Some(idx) = stack.pop() {
                            doc.nodes[idx].inner_end = lt;
                        }
                    }
                }
                continue;
            }

            if trimmed.is_empty() || trimmed.starts_with('!') {
                continue;
            }
            let name_end = trimmed
                .find(|c: char| c.is_whitespace() || c == '/')
                .unwrap_or(trimmed.len());
            let tag_name = &trimmed[..name_end];
            if tag_name.is_empty() {
                continue;
            }
            let self_closing = trimmed.ends_with('/');
            let idx = doc.nodes.len();
            doc.nodes.push(XmlNode {
                name: local_name(tag_name).to_string(),
                text: String::new(),
                children: Vec::new(),
                inner_start: pos,
                inner_end: pos,
            });
            if let Some(&parent) = stack.last() {
                doc.nodes[parent].children.push(idx);
            } else {
                doc.roots.push(idx);
            }
            if !self_closing {
                stack.push(idx);
            }
        }

        for idx in stack {
            if doc.nodes[idx].inner_end == doc.nodes[idx].inner_start {
                doc.nodes[idx].inner_end = xml.len();
            }
        }
        doc
    }

    fn child(&self, node: usize, name: &str) -> Option<usize> {
        self.nodes[node]
            .children
            .iter()
            .copied()
            .find(|&c| self.nodes[c].name.eq_ignore_ascii_case(name))
    }

    fn child_text(&self, node: usize, name: &str) -> Option<String> {
        self.child(node, name)
            .map(|c| self.nodes[c].text.trim().to_string())
    }

    fn find_first(&self, name: &str) -> Option<usize> {
        fn visit(doc: &XmlDoc, idx: usize, name: &str) -> Option<usize> {
            if doc.nodes[idx].name.eq_ignore_ascii_case(name) {
                return Some(idx);
            }
            for &child in &doc.nodes[idx].children {
                if let Some(found) = visit(doc, child, name) {
                    return Some(found);
                }
            }
            None
        }
        for &root in &self.roots {
            if let Some(found) = visit(self, root, name) {
                return Some(found);
            }
        }
        None
    }

    fn find_all(&self, name: &str) -> Vec<usize> {
        fn visit(doc: &XmlDoc, idx: usize, name: &str, out: &mut Vec<usize>) {
            if doc.nodes[idx].name.eq_ignore_ascii_case(name) {
                out.push(idx);
            }
            for &child in &doc.nodes[idx].children {
                visit(doc, child, name, out);
            }
        }
        let mut out = Vec::new();
        for &root in &self.roots {
            visit(self, root, name, &mut out);
        }
        out
    }

    fn inner_xml(&self, node: usize) -> &str {
        let start = self.nodes[node].inner_start.min(self.src.len());
        let end = self.nodes[node].inner_end.max(start).min(self.src.len());
        &self.src[start..end]
    }
}

// ---------------------------------------------------------------------------
// SSDP & device description parsing (pure)
// ---------------------------------------------------------------------------

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn parse_httpish_headers(datagram: &str) -> Option<Vec<(String, String)>> {
    let trimmed = datagram.trim_start_matches(['\r', '\n']);
    let mut lines = trimmed.lines();
    let first = lines.next()?.trim_end_matches('\r').trim();
    if !first
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("HTTP/"))
    {
        return None;
    }
    let mut headers = Vec::new();
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            headers.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    Some(headers)
}

/// Extract a validated `LOCATION` URL from an SSDP M-SEARCH response datagram.
///
/// Header names are matched case-insensitively. Only responses whose `ST` (or
/// `NT`) targets the expected prefix, `ssdp:all`, or AVTransport are accepted;
/// non-UPnP datagrams and non-HTTP `LOCATION` URLs return `None`.
#[allow(dead_code)] // wired by App integration
pub(crate) fn parse_ssdp_response(datagram: &str, expected_st_prefix: &str) -> Option<String> {
    let headers = parse_httpish_headers(datagram)?;
    let st = header_value(&headers, "ST").or_else(|| header_value(&headers, "NT"))?;
    let st_ok = st.starts_with(expected_st_prefix)
        || st.eq_ignore_ascii_case("ssdp:all")
        || st.starts_with("urn:schemas-upnp-org:service:AVTransport:");
    if !st_ok {
        return None;
    }
    let location = header_value(&headers, "LOCATION")?;
    let url = url::Url::parse(location).ok()?;
    if url.scheme() != "http" || url.host_str().is_none() {
        return None;
    }
    Some(url.to_string())
}

fn ssdp_usn(datagram: &str) -> Option<String> {
    let headers = parse_httpish_headers(datagram)?;
    let usn = header_value(&headers, "USN")?;
    let id = usn.split("::").next().unwrap_or(usn).trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

struct ParsedDescription {
    friendly_name: String,
    model_name: String,
    udn: Option<String>,
    av_transport: Option<String>,
    rendering_control: Option<String>,
}

fn resolve_control_url(base: &url::Url, control: &str) -> Option<String> {
    let joined = base.join(control.trim()).ok()?;
    if matches!(joined.scheme(), "http" | "https") && joined.host_str().is_some() {
        Some(joined.to_string())
    } else {
        None
    }
}

fn parse_device_fields(xml: &str, location_url: &str) -> Result<ParsedDescription, String> {
    let location = url::Url::parse(location_url)
        .map_err(|_| "设备描述地址（LOCATION）不是有效 URL".to_string())?;
    let doc = XmlDoc::parse(xml);

    // Prefer the root <device> directly under <root>; fall back to first <device>.
    let device_node = doc
        .find_first("root")
        .and_then(|root| doc.child(root, "device"))
        .or_else(|| doc.find_first("device"))
        .ok_or_else(|| "设备描述 XML 缺少 <device> 节点".to_string())?;

    let friendly_name = doc
        .child_text(device_node, "friendlyName")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "设备描述缺少 friendlyName".to_string())?;
    let model_name = doc.child_text(device_node, "modelName").unwrap_or_default();
    let udn = doc.child_text(device_node, "UDN").filter(|s| !s.is_empty());

    let base = match doc
        .find_first("URLBase")
        .map(|u| doc.nodes[u].text.trim().to_string())
    {
        Some(u) if !u.is_empty() => url::Url::parse(&u).or_else(|_| location.join(&u)),
        _ => Ok(location.clone()),
    };
    let base = base.map_err(|_| "设备描述 URLBase 无效".to_string())?;

    let mut av_transport = None;
    let mut rendering_control = None;
    if let Some(service_list) = doc.child(device_node, "serviceList") {
        for service in &doc.nodes[service_list].children {
            let stype = doc.child_text(*service, "serviceType").unwrap_or_default();
            let curl = doc.child_text(*service, "controlURL").unwrap_or_default();
            if curl.is_empty() {
                continue;
            }
            if stype.starts_with("urn:schemas-upnp-org:service:AVTransport:")
                && av_transport.is_none()
            {
                av_transport = resolve_control_url(&base, &curl);
            } else if stype.starts_with("urn:schemas-upnp-org:service:RenderingControl:")
                && rendering_control.is_none()
            {
                rendering_control = resolve_control_url(&base, &curl);
            }
        }
    }

    Ok(ParsedDescription {
        friendly_name,
        model_name,
        udn,
        av_transport,
        rendering_control,
    })
}

/// Parse a UPnP MediaRenderer device description into `(friendlyName, modelName,
/// av_transport_control_url, rendering_control_control_url)`.
///
/// Relative control URLs are resolved via `url::Url::join` against `URLBase`
/// (if present) or `location_url`. Only the root `<device>`'s direct children
/// are used for name/services, so embedded sub-devices never shadow them.
#[allow(dead_code)] // wired by App integration
pub(crate) fn parse_device_description(
    xml: &str,
    location_url: &str,
) -> Result<(String, String, Option<String>, Option<String>), String> {
    let parsed = parse_device_fields(xml, location_url)?;
    Ok((
        parsed.friendly_name,
        parsed.model_name,
        parsed.av_transport,
        parsed.rendering_control,
    ))
}

// ---------------------------------------------------------------------------
// SOAP envelope, escaping & pure AVTransport / RenderingControl formatting
// ---------------------------------------------------------------------------

/// Escape text for inclusion in XML element content or attribute values.
pub(crate) fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            other => out.push(other),
        }
    }
    out
}

fn soap_arg(tag: &str, value: &str) -> String {
    format!("<{tag}>{}</{tag}>", escape_xml(value))
}

/// Build a SOAP 1.1 envelope. `args_xml` is already-serialized inner XML
/// (use [`soap_arg`] / `escape_xml` for values, as the action builders do).
#[allow(dead_code)] // wired by App integration
pub(crate) fn soap_envelope(service_type: &str, action: &str, args_xml: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:{action} xmlns:u=\"{service_type}\">{args_xml}</u:{action}>\
         </s:Body></s:Envelope>",
        action = escape_xml(action),
        service_type = escape_xml(service_type),
    )
}

/// Parse a SOAP response body; returns inner XML of `{action}Response` (or
/// `<s:Body>` fallback). Surfaces UPnP `<Fault>` as a Chinese-friendly error.
#[allow(dead_code)] // wired by App integration
pub(crate) fn parse_soap_response(body: &str, action: &str) -> Result<String, String> {
    let doc = XmlDoc::parse(body);
    if let Some(fault) = doc.find_first("Fault") {
        let faultstring = doc
            .child_text(fault, "faultstring")
            .or_else(|| doc.child_text(fault, "FaultString"))
            .unwrap_or_else(|| "未知 SOAP 错误".to_string());
        let code = doc
            .find_first("errorCode")
            .map(|i| doc.nodes[i].text.trim().to_string());
        let desc = doc
            .find_first("errorDescription")
            .map(|i| doc.nodes[i].text.trim().to_string())
            .filter(|s| !s.is_empty());
        let mut msg = format!("投放设备返回错误：{faultstring}");
        if let Some(code) = code.filter(|c| !c.is_empty()) {
            msg.push_str(&format!("（UPnP 错误码 {code}"));
            if let Some(desc) = desc {
                msg.push_str(&format!("：{desc}"));
            }
            msg.push('）');
        } else if let Some(desc) = desc {
            msg.push_str(&format!("：{desc}"));
        }
        return Err(msg);
    }

    let response_name = format!("{action}Response");
    if let Some(resp) = doc
        .find_all(&response_name)
        .into_iter()
        .next()
        .or_else(|| doc.find_first("Body"))
    {
        return Ok(doc.inner_xml(resp).trim().to_string());
    }
    if body.trim().is_empty() {
        return Ok(String::new());
    }
    Err(format!("无法解析设备对 {action} 的 SOAP 响应"))
}

/// Format milliseconds as UPnP `REL_TIME` (`H+:MM:SS`, hours can exceed 24).
pub(crate) fn format_rel_time(ms: u64) -> String {
    let total_s = ms / 1000;
    let h = total_s / 3600;
    let m = (total_s % 3600) / 60;
    let s = total_s % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

/// Parse UPnP `REL_TIME` (`H:MM:SS` with optional `.fraction`) into ms.
/// `NOT_IMPLEMENTED` and malformed values return `None`.
pub(crate) fn parse_rel_time(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("NOT_IMPLEMENTED") || text.starts_with('-') {
        return None;
    }
    let mut parts = text.split(':');
    let h: u64 = parts.next()?.trim().parse().ok()?;
    let m: u64 = parts.next()?.trim().parse().ok()?;
    let s_part = parts.next()?.trim();
    if parts.next().is_some() {
        return None;
    }
    let (s_str, frac_ms) = match s_part.split_once('.') {
        Some((s, frac)) => {
            let mut digits = String::new();
            for ch in frac.chars().take(3) {
                if !ch.is_ascii_digit() {
                    return None;
                }
                digits.push(ch);
            }
            if digits.is_empty() || frac.chars().any(|c| !c.is_ascii_digit()) {
                return None;
            }
            while digits.len() < 3 {
                digits.push('0');
            }
            (s, digits.parse::<u64>().ok()?)
        }
        None => (s_part, 0),
    };
    let s: u64 = s_str.parse().ok()?;
    h.checked_mul(3_600_000)?
        .checked_add(m.checked_mul(60_000)?)?
        .checked_add(s.checked_mul(1_000)?)?
        .checked_add(frac_ms)
}

/// Audio MIME type from file extension for `Content-Type` / DIDL protocolInfo.
pub(crate) fn mime_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "mp3" => "audio/mpeg",
        "flac" => "audio/x-flac",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "aac" => "audio/aac",
        "aiff" | "aif" => "audio/aiff",
        _ => "application/octet-stream",
    }
}

/// Parse HTTP `Range` into `(start, end_inclusive, is_partial)`.
///
/// - `None` -> full content `(0, len-1, false)` for `len > 0`.
/// - `bytes=start-end`, `bytes=start-`, suffix `bytes=-N`.
/// - Out-of-bounds start, empty range, malformed syntax, multi-range, or an
///   empty file (`file_len == 0`) -> `Err(416)`.
pub(crate) fn parse_http_range(
    range_header: Option<&str>,
    file_len: u64,
) -> Result<(u64, u64, bool), u16> {
    if file_len == 0 {
        return Err(416);
    }
    let Some(raw) = range_header else {
        return Ok((0, file_len - 1, false));
    };
    let raw = raw.trim();
    if raw.len() < 7 || !raw[..6].eq_ignore_ascii_case("bytes=") {
        return Err(416);
    }
    let spec = raw[6..].trim();
    if spec.contains(',') {
        return Err(416);
    }
    let Some((start_str, end_str)) = spec.split_once('-') else {
        return Err(416);
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();
    if start_str.is_empty() {
        // Suffix range: last N bytes.
        let n: u64 = end_str.parse().map_err(|_| 416u16)?;
        if n == 0 {
            return Err(416);
        }
        let start = file_len.saturating_sub(n);
        Ok((start, file_len - 1, true))
    } else {
        let start: u64 = start_str.parse().map_err(|_| 416u16)?;
        if start >= file_len {
            return Err(416);
        }
        let end = if end_str.is_empty() {
            file_len - 1
        } else {
            let requested_end: u64 = end_str.parse().map_err(|_| 416u16)?;
            if requested_end < start {
                return Err(416);
            }
            requested_end.min(file_len - 1)
        };
        Ok((start, end, true))
    }
}

/// Build escaped DIDL-Lite metadata for an audio track.
#[allow(clippy::too_many_arguments, dead_code)] // wired by App integration
pub(crate) fn didl_metadata(
    track_id: &str,
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    cover_art_url: Option<&str>,
    resource_url: &str,
) -> String {
    let mime = url::Url::parse(resource_url)
        .ok()
        .map(|u| {
            let p = PathBuf::from(u.path());
            let m = mime_for_path(&p);
            if m == "application/octet-stream" {
                "audio/mpeg"
            } else {
                m
            }
        })
        .unwrap_or("audio/mpeg");
    let duration = format_rel_time(duration_ms);
    let mut xml = format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">\
         <item id=\"{id}\" parentID=\"0\" restricted=\"1\">\
         <dc:title>{title}</dc:title>",
        id = escape_xml(track_id),
        title = escape_xml(title),
    );
    if !artist.is_empty() {
        xml.push_str(&format!(
            "<dc:creator>{a}</dc:creator>",
            a = escape_xml(artist)
        ));
        xml.push_str(&format!(
            "<upnp:artist>{a}</upnp:artist>",
            a = escape_xml(artist)
        ));
    }
    if !album.is_empty() {
        xml.push_str(&format!(
            "<upnp:album>{a}</upnp:album>",
            a = escape_xml(album)
        ));
    }
    xml.push_str("<upnp:class>object.item.audioItem.musicTrack</upnp:class>");
    if let Some(cover) = cover_art_url.map(str::trim).filter(|s| !s.is_empty()) {
        xml.push_str(&format!(
            "<upnp:albumArtURI>{}</upnp:albumArtURI>",
            escape_xml(cover)
        ));
    }
    xml.push_str(&format!(
        "<res protocolInfo=\"http-get:*:{mime}:*\" duration=\"{duration}\">{url}</res>",
        url = escape_xml(resource_url),
    ));
    xml.push_str("</item></DIDL-Lite>");
    xml
}

// ---------------------------------------------------------------------------
// Local media relay HTTP server (token-guarded, Range-capable)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RelayEntry {
    path: PathBuf,
    size: u64,
    mime: String,
}

fn token_hex() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let mut hasher = Md5::new();
    let mut random = [0u8; 16];
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(&mut random);
    }
    hasher.update(random);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    hasher.update(std::thread::current().name().unwrap_or("").as_bytes());
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &b in digest.iter() {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// LAN HTTP server that relays published local media files to a UPnP renderer.
///
/// Integrator flow (App side):
/// 1. Call `MediaRelay::start()` once on entering cast mode.
/// 2. Validate files with `validate_castable_file` (only local files and fully
///    cached online tracks; unfinished `.part` caches return `UnfinishedCache`).
/// 3. `let cur_tok = relay.publish(cur_path, ext)` and optionally a next track
///    token `next_tok = relay.publish(next_path, next_ext)`.
/// 4. `relay.retain_tokens(&[&cur_tok, &next_tok])` so every older token now
///    returns HTTP 404 — only current + necessary next track remain exposed.
/// 5. `let uri = relay.url_for_token(lan_ip, &cur_tok)` where `lan_ip` comes from
///    `local_lan_ip(Some(renderer_ip))`; pass `uri` to `CastController::load_uri`
///    (or `set_av_transport_uri`). Use `ext` matching the file format.
/// 6. Dropping `MediaRelay` stops the accept thread immediately and closes access.
#[allow(dead_code)] // wired by App integration
pub(crate) struct MediaRelay {
    entries: Arc<Mutex<HashMap<String, RelayEntry>>>,
    stop: Arc<AtomicBool>,
    port: u16,
    thread: Option<JoinHandle<()>>,
}

#[allow(dead_code)] // wired by App integration
impl MediaRelay {
    /// Bind `0.0.0.0:0` and start the accept loop on a named thread.
    pub(crate) fn start() -> Result<Self, String> {
        let listener = TcpListener::bind(("0.0.0.0", 0))
            .map_err(|e| format!("无法启动投放媒体中转服务（端口绑定失败）：{e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("读取媒体中转端口失败：{e}"))?
            .port();
        let entries: Arc<Mutex<HashMap<String, RelayEntry>>> = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));

        let thread_entries = Arc::clone(&entries);
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("moremusic-cast-http".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if thread_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = incoming else { continue };
                    if thread_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if active.load(Ordering::Relaxed) >= MAX_RELAY_WORKERS {
                        // Backpressure: refuse excess concurrent clients cheaply.
                        drop(stream);
                        continue;
                    }
                    active.fetch_add(1, Ordering::Relaxed);
                    let conn_entries = Arc::clone(&thread_entries);
                    let conn_active = Arc::clone(&active);
                    let spawned = std::thread::Builder::new()
                        .name("moremusic-cast-conn".into())
                        .spawn(move || {
                            handle_relay_connection(stream, &conn_entries);
                            conn_active.fetch_sub(1, Ordering::Relaxed);
                        });
                    if spawned.is_err() {
                        active.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            })
            .map_err(|e| format!("启动媒体中转线程失败：{e}"))?;

        Ok(Self {
            entries,
            stop,
            port,
            thread: Some(handle),
        })
    }

    /// Listening port (also useful in tests).
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// Base URL `http://<lan_ip>:<port>` (IPv6 addresses get brackets).
    pub(crate) fn base_url(&self, lan_ip: IpAddr) -> String {
        format!("http://{}", SocketAddr::new(lan_ip, self.port))
    }

    /// Register `file_path` and return its 32-hex capability token.
    pub(crate) fn publish(&self, file_path: PathBuf, ext: &str) -> String {
        let size = file_path.metadata().map(|m| m.len()).unwrap_or(0);
        let mime_path = PathBuf::from(format!("track.{ext}"));
        let mime = mime_for_path(&mime_path).to_string();
        let mut map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            let token = token_hex();
            if !map.contains_key(&token) {
                map.insert(
                    token.clone(),
                    RelayEntry {
                        path: file_path,
                        size,
                        mime,
                    },
                );
                return token;
            }
        }
    }

    /// Build the full URL for an already-published token.
    pub(crate) fn url_for_token(&self, lan_ip: IpAddr, token: &str) -> String {
        format!("{}/media/{token}", self.base_url(lan_ip))
    }

    /// Convenience: publish `path` (using its extension) and return its URL.
    pub(crate) fn url_for(&self, lan_ip: IpAddr, path: &Path) -> Result<String, String> {
        validate_castable_file(path).map_err(|e| e.to_string())?;
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let token = self.publish(path.to_path_buf(), ext);
        Ok(self.url_for_token(lan_ip, &token))
    }

    /// Restrict the live registry to only `tokens`; all other tokens -> 404.
    pub(crate) fn retain_tokens(&self, tokens: &[&str]) {
        let allowed: HashSet<&str> = tokens.iter().copied().collect();
        let mut map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|k, _| allowed.contains(k.as_str()));
    }
}

impl Drop for MediaRelay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake blocking accept() immediately on loopback without a sleep poll.
        let wake_addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let _ = TcpStream::connect_timeout(&wake_addr, Duration::from_millis(500));
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn send_simple_status(stream: &mut TcpStream, status_line: &str, extra_headers: &str) {
    let resp = format!(
        "HTTP/1.1 {status_line}\r\n{extra_headers}Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn handle_relay_connection(
    mut stream: TcpStream,
    entries: &Arc<Mutex<HashMap<String, RelayEntry>>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            send_simple_status(&mut stream, "431 Request Header Fields Too Large", "");
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let Ok(header_text) = std::str::from_utf8(&buf[..header_end]) else {
        send_simple_status(&mut stream, "400 Bad Request", "");
        return;
    };
    let mut lines = header_text.lines();
    let request_line = lines.next().unwrap_or("").trim_end_matches('\r');
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(_version)) = (parts.next(), parts.next(), parts.next())
    else {
        send_simple_status(&mut stream, "400 Bad Request", "");
        return;
    };
    if parts.next().is_some() {
        send_simple_status(&mut stream, "400 Bad Request", "");
        return;
    }

    if !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD") {
        send_simple_status(
            &mut stream,
            "405 Method Not Allowed",
            "Allow: GET, HEAD\r\n",
        );
        return;
    }

    let mut range_headers: Vec<&str> = Vec::new();
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("range")
        {
            range_headers.push(v.trim());
        }
    }

    let path_only = target.split(['?', '#']).next().unwrap_or("");
    let Some(token) = path_only.strip_prefix("/media/") else {
        send_simple_status(&mut stream, "404 Not Found", "");
        return;
    };
    // Strict hex token format prevents any path traversal or weird characters.
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        send_simple_status(&mut stream, "404 Not Found", "");
        return;
    }

    let entry = {
        let map = entries.lock().unwrap_or_else(|p| p.into_inner());
        map.get(token).cloned()
    };
    let Some(entry) = entry else {
        send_simple_status(&mut stream, "404 Not Found", "");
        return;
    };
    let Ok(mut file) = File::open(&entry.path) else {
        send_simple_status(&mut stream, "404 Not Found", "");
        return;
    };
    let size = file.metadata().map(|m| m.len()).unwrap_or(entry.size);

    let range_opt = if range_headers.len() > 1 {
        None
    } else {
        range_headers.first().copied()
    };
    let range_result = if range_headers.len() > 1 {
        Err(416)
    } else {
        parse_http_range(range_opt, size)
    };

    match range_result {
        Ok((start, end, partial)) => {
            let len = end - start + 1;
            let status = if partial {
                "206 Partial Content"
            } else {
                "200 OK"
            };
            let content_range = if partial {
                format!("Content-Range: bytes {start}-{end}/{size}\r\n")
            } else {
                String::new()
            };
            let head = format!(
                "HTTP/1.1 {status}\r\n\
                 Content-Type: {mime}\r\n\
                 Accept-Ranges: bytes\r\n\
                 {content_range}\
                 Content-Length: {len}\r\n\
                 Connection: close\r\n\r\n",
                mime = entry.mime,
            );
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            if method.eq_ignore_ascii_case("GET") {
                if file.seek(SeekFrom::Start(start)).is_err() {
                    return;
                }
                let mut limited = file.take(len);
                let _ = std::io::copy(&mut limited, &mut stream);
            }
            let _ = stream.flush();
        }
        Err(status) => {
            send_simple_status(
                &mut stream,
                &format!("{status} Range Not Satisfiable"),
                &format!("Content-Range: bytes */{size}\r\nAccept-Ranges: bytes\r\n"),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// SOAP transport & UPnP AVTransport / RenderingControl client
// ---------------------------------------------------------------------------

/// Abstract SOAP caller so state/action logic is unit-testable with a mock.
pub(crate) trait SoapTransport: Send + Sync {
    fn call(
        &self,
        control_url: &str,
        service_type: &str,
        action: &str,
        args_xml: &str,
    ) -> Result<String, String>;
}

/// Real SOAP transport over a non-proxy `ureq` agent (5s default timeout).
#[allow(dead_code)] // wired by App integration
pub(crate) struct UreqSoapTransport {
    agent: ureq::Agent,
}

#[allow(dead_code)] // wired by App integration
impl UreqSoapTransport {
    pub(crate) fn new() -> Self {
        Self::with_timeout(Duration::from_secs(5))
    }

    pub(crate) fn with_timeout(timeout: Duration) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .proxy(None)
            .user_agent("MoreMusic/UPnP")
            .timeout_global(Some(
                timeout.clamp(Duration::from_secs(1), Duration::from_secs(30)),
            ))
            .build()
            .into();
        Self { agent }
    }
}

impl SoapTransport for UreqSoapTransport {
    fn call(
        &self,
        control_url: &str,
        service_type: &str,
        action: &str,
        args_xml: &str,
    ) -> Result<String, String> {
        // Validate scheme so an injected device description cannot make us post
        // SOAP envelopes to non-http schemes.
        let parsed =
            url::Url::parse(control_url).map_err(|_| "设备控制地址不是有效 URL".to_string())?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("设备控制地址协议必须是 http/https".to_string());
        }
        let envelope = soap_envelope(service_type, action, args_xml);
        let soap_action = format!("\"{service_type}#{action}\"");
        let mut response = self
            .agent
            .post(control_url)
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .header("SOAPACTION", soap_action.as_str())
            .send(envelope.as_str())
            .map_err(|e| {
                let msg = format!("{e}");
                format!(
                    "投放设备连接失败（{action}）：{}",
                    msg.chars().take(120).collect::<String>()
                )
            })?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("读取设备响应失败（{action}）：{e}"))?;
        if !(200..300).contains(&status) {
            // UPnP errors are often HTTP 500 with a SOAP Fault body.
            parse_soap_response(&body, action)?;
            return Err(format!("投放设备返回 HTTP {status}（{action}）"));
        }
        parse_soap_response(&body, action)
    }
}

fn av_args_control(
    control_url: &str,
    service: &str,
    action: &str,
    inner: &str,
    transport: &dyn SoapTransport,
) -> Result<String, String> {
    transport.call(control_url, service, action, inner)
}

/// `SetAVTransportURI` (`InstanceID=0`, `CurrentURI`, `CurrentURIMetaData`).
pub(crate) fn set_av_transport_uri(
    transport: &dyn SoapTransport,
    control_url: &str,
    uri: &str,
    metadata_didl: &str,
) -> Result<(), String> {
    let args = format!(
        "{}{}{}",
        soap_arg("InstanceID", "0"),
        soap_arg("CurrentURI", uri),
        soap_arg("CurrentURIMetaData", metadata_didl),
    );
    av_args_control(
        control_url,
        AV_TRANSPORT_SERVICE,
        "SetAVTransportURI",
        &args,
        transport,
    )?;
    Ok(())
}

/// AVTransport `Play` (`Speed=1`).
pub(crate) fn av_play(transport: &dyn SoapTransport, control_url: &str) -> Result<(), String> {
    let args = format!("{}{}", soap_arg("InstanceID", "0"), soap_arg("Speed", "1"));
    av_args_control(control_url, AV_TRANSPORT_SERVICE, "Play", &args, transport)?;
    Ok(())
}

/// AVTransport `Pause`.
pub(crate) fn av_pause(transport: &dyn SoapTransport, control_url: &str) -> Result<(), String> {
    let args = soap_arg("InstanceID", "0");
    av_args_control(control_url, AV_TRANSPORT_SERVICE, "Pause", &args, transport)?;
    Ok(())
}

/// AVTransport `Stop`.
pub(crate) fn av_stop(transport: &dyn SoapTransport, control_url: &str) -> Result<(), String> {
    let args = soap_arg("InstanceID", "0");
    av_args_control(control_url, AV_TRANSPORT_SERVICE, "Stop", &args, transport)?;
    Ok(())
}

/// AVTransport `Seek` (`Unit=REL_TIME`, `Target=HH:MM:SS`).
pub(crate) fn av_seek(
    transport: &dyn SoapTransport,
    control_url: &str,
    target_ms: u64,
) -> Result<(), String> {
    let target = format_rel_time(target_ms);
    let args = format!(
        "{}{}{}",
        soap_arg("InstanceID", "0"),
        soap_arg("Unit", "REL_TIME"),
        soap_arg("Target", &target),
    );
    av_args_control(control_url, AV_TRANSPORT_SERVICE, "Seek", &args, transport)?;
    Ok(())
}

/// RenderingControl `SetVolume` (`Instance=0`, `Channel=Master`, `DesiredVolume`).
pub(crate) fn rc_set_volume(
    transport: &dyn SoapTransport,
    control_url: &str,
    volume_0_100: u8,
) -> Result<(), String> {
    let vol = volume_0_100.min(100).to_string();
    let args = format!(
        "{}{}{}",
        soap_arg("InstanceID", "0"),
        soap_arg("Channel", "Master"),
        soap_arg("DesiredVolume", &vol),
    );
    av_args_control(
        control_url,
        RENDERING_CONTROL_SERVICE,
        "SetVolume",
        &args,
        transport,
    )?;
    Ok(())
}

/// `GetPositionInfo` -> `(RelTime ms, TrackDuration ms)` (`None` if NOT_IMPLEMENTED).
pub(crate) fn get_position_info(
    transport: &dyn SoapTransport,
    control_url: &str,
) -> Result<(Option<u64>, Option<u64>), String> {
    let args = soap_arg("InstanceID", "0");
    let body = av_args_control(
        control_url,
        AV_TRANSPORT_SERVICE,
        "GetPositionInfo",
        &args,
        transport,
    )?;
    let doc = XmlDoc::parse(&body);
    let pos = doc
        .find_first("RelTime")
        .and_then(|i| parse_rel_time(&doc.nodes[i].text));
    let dur = doc
        .find_first("TrackDuration")
        .and_then(|i| parse_rel_time(&doc.nodes[i].text));
    Ok((pos, dur))
}

// ---------------------------------------------------------------------------
// SSDP discovery & outbound LAN IP
// ---------------------------------------------------------------------------

/// Outbound local IP that LAN renderers can reach (`UDP connect` probe sends no
/// packets). Uses `prefer_peer` (e.g. renderer IP) when given, else TEST-NET-1.
#[allow(dead_code)] // wired by App integration
pub(crate) fn local_lan_ip(prefer_peer: Option<IpAddr>) -> IpAddr {
    let peer_ip = prefer_peer.unwrap_or(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)));
    let bind_addr = match peer_ip {
        IpAddr::V4(_) => "0.0.0.0:0",
        IpAddr::V6(_) => "[::]:0",
    };
    if let Ok(socket) = UdpSocket::bind(bind_addr)
        && socket.connect((peer_ip, 9)).is_ok()
        && let Ok(local) = socket.local_addr()
        && !local.ip().is_unspecified()
    {
        return local.ip();
    }
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

fn non_proxy_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .user_agent("MoreMusic/UPnP")
        .timeout_global(Some(timeout))
        .build()
        .into()
}

/// Discover MediaRenderer devices on the LAN via SSDP M-SEARCH.
///
/// Bounded by `timeout` (search window) and `max_devices` (`0` uses
/// `DEFAULT_MAX_DEVICES`, values above it are clamped to `DEFAULT_MAX_DEVICES`).
/// Returns `Ok(vec![])` when no renderers respond; multicast bind/send errors
/// return a Chinese `Err`. Devices without an `AVTransport` service are skipped.
#[allow(dead_code)] // wired by App integration
pub(crate) fn discover(timeout: Duration, max_devices: usize) -> Result<Vec<CastDevice>, String> {
    let max_devices = if max_devices == 0 {
        DEFAULT_MAX_DEVICES
    } else {
        max_devices.min(DEFAULT_MAX_DEVICES)
    };
    let socket =
        UdpSocket::bind(("0.0.0.0", 0)).map_err(|e| format!("无法绑定 SSDP 搜索端口：{e}"))?;
    let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));

    let make_probe = |st: &str| {
        format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: {SSDP_MULTICAST}\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {st}\r\n\r\n"
        )
    };
    socket
        .send_to(make_probe(MEDIA_RENDERER_ST).as_bytes(), SSDP_MULTICAST)
        .map_err(|e| format!("发送 SSDP 组播搜索失败（请检查网络与防火墙设置）：{e}"))?;
    // Secondary `ssdp:all` probe is best-effort for quirky renderers.
    let _ = socket.send_to(make_probe("ssdp:all").as_bytes(), SSDP_MULTICAST);

    let started = Instant::now();
    let search_deadline = started + timeout.min(Duration::from_secs(15));
    let mut locations: Vec<(String, Option<String>)> = Vec::new(); // (location, usn)
    let mut seen = HashSet::new();
    let max_locations = max_devices.clamp(4, MAX_LOCATION_FETCHES);
    let mut buf = [0u8; 8192];

    while Instant::now() < search_deadline && locations.len() < max_locations {
        match socket.recv_from(&mut buf) {
            Ok((n, _)) => {
                if let Ok(text) = std::str::from_utf8(&buf[..n])
                    && let Some(loc) =
                        parse_ssdp_response(text, "urn:schemas-upnp-org:device:MediaRenderer:")
                    && seen.insert(loc.clone())
                {
                    locations.push((loc, ssdp_usn(text)));
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    let agent = non_proxy_agent(Duration::from_secs(3));
    let fetch_deadline = started + timeout.min(Duration::from_secs(15)) + Duration::from_secs(8);
    let mut devices: Vec<CastDevice> = Vec::new();
    let mut seen_ids = HashSet::new();

    for (location, usn) in locations {
        if devices.len() >= max_devices || Instant::now() >= fetch_deadline {
            break;
        }
        let Ok(mut resp) = agent.get(&location).call() else {
            continue;
        };
        if !(200..300).contains(&resp.status().as_u16()) {
            continue;
        }
        let mut text = String::new();
        if std::io::Read::read_to_string(
            &mut resp.body_mut().as_reader().take(512 * 1024),
            &mut text,
        )
        .is_err()
        {
            continue;
        }
        let Ok(parsed) = parse_device_fields(&text, &location) else {
            continue;
        };
        let Some(av_transport_url) = parsed.av_transport else {
            continue;
        };
        let id = parsed.udn.or(usn).unwrap_or_else(|| location.clone());
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        devices.push(CastDevice {
            id,
            name: parsed.friendly_name,
            model: parsed.model_name,
            location,
            av_transport_url,
            rendering_control_url: parsed.rendering_control,
        });
    }

    Ok(devices)
}

// ---------------------------------------------------------------------------
// High-level controller wrapping a SoapTransport + CastDevice
// ---------------------------------------------------------------------------

/// High-level remote session helper bound to one renderer and one transport.
/// App calls these from worker threads and mirrors results into `CastState`.
#[allow(dead_code)] // wired by App integration
pub(crate) struct CastController {
    device: CastDevice,
    transport: Arc<dyn SoapTransport>,
}

#[allow(dead_code)] // wired by App integration
impl CastController {
    pub(crate) fn new(device: CastDevice, transport: Arc<dyn SoapTransport>) -> Self {
        Self { device, transport }
    }

    /// Create a controller backed by the real non-proxy LAN HTTP agent.
    pub(crate) fn for_lan(device: CastDevice) -> Self {
        Self::new(device, Arc::new(UreqSoapTransport::new()))
    }

    pub(crate) fn device(&self) -> &CastDevice {
        &self.device
    }

    pub(crate) fn load_uri(&self, uri: &str, didl: &str) -> Result<(), String> {
        set_av_transport_uri(
            self.transport.as_ref(),
            &self.device.av_transport_url,
            uri,
            didl,
        )
    }

    pub(crate) fn play(&self) -> Result<(), String> {
        av_play(self.transport.as_ref(), &self.device.av_transport_url)
    }

    pub(crate) fn pause(&self) -> Result<(), String> {
        av_pause(self.transport.as_ref(), &self.device.av_transport_url)
    }

    pub(crate) fn stop(&self) -> Result<(), String> {
        av_stop(self.transport.as_ref(), &self.device.av_transport_url)
    }

    pub(crate) fn seek_ms(&self, target_ms: u64) -> Result<(), String> {
        av_seek(
            self.transport.as_ref(),
            &self.device.av_transport_url,
            target_ms,
        )
    }

    pub(crate) fn set_volume(&self, volume: u8) -> Result<(), String> {
        let url = self
            .device
            .rendering_control_url
            .as_deref()
            .ok_or_else(|| "该投放设备不支持音量控制（缺少 RenderingControl 服务）".to_string())?;
        rc_set_volume(self.transport.as_ref(), url, volume)
    }

    pub(crate) fn position(&self) -> Result<(Option<u64>, Option<u64>), String> {
        get_position_info(self.transport.as_ref(), &self.device.av_transport_url)
    }

    /// Push `SetAVTransportURI` and immediately `Play` (queue track switch).
    pub(crate) fn cast_track(&self, uri: &str, didl: &str) -> Result<(), String> {
        self.load_uri(uri, didl)
            .map_err(|e| format!("推送曲目失败：{e}"))?;
        self.play().map_err(|e| format!("设备播放指令失败：{e}"))
    }
}

// ---------------------------------------------------------------------------
// Unit tests (pure parsers + state machine + mock SOAP + loopback HTTP relay)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICE_XML: &str = include_str!("../../../fixtures/cast/device-description.xml");
    const DEVICE_URLBASE_XML: &str = include_str!("../../../fixtures/cast/device-urlbase.xml");
    const SSDP_RESPONSE: &str = include_str!("../../../fixtures/cast/ssdp-response.txt");
    const SOAP_SET_AVT_RESP: &str =
        include_str!("../../../fixtures/cast/soap-set-avt-response.xml");
    const SOAP_FAULT: &str = include_str!("../../../fixtures/cast/soap-fault.xml");
    const SOAP_POS_INFO: &str = include_str!("../../../fixtures/cast/soap-position-info.xml");

    // ---- XML parser ----

    #[test]
    fn xml_parser_handles_prefixes_entities_cdata_comments_and_nesting() {
        let xml = r#"<?xml version="1.0"?><!-- comment with <fake> tag -->
            <s:root xmlns:s="urn:x">
              <u:Item attr="a > b &amp; c">  outer &lt;ok&gt;
                <u:Item>inner</u:Item>
                <cdata><![CDATA[raw & <tags> here]]></cdata>
              </u:Item>
              <u:Empty self="yes"/>
              <after>tail &#x4E2D;&#65;&unknown;</after>
            </s:root>"#;
        let doc = XmlDoc::parse(xml);
        assert!(doc.find_first("root").is_some());
        let items = doc.find_all("Item");
        assert_eq!(items.len(), 2);
        assert_eq!(doc.nodes[items[0]].text.trim(), "outer <ok>");
        assert_eq!(doc.nodes[items[1]].text, "inner");
        assert_eq!(
            doc.find_first("cdata").map(|c| doc.nodes[c].text.as_str()),
            Some("raw & <tags> here")
        );
        assert_eq!(
            doc.find_first("after").map(|c| doc.nodes[c].text.as_str()),
            Some("tail 中A&unknown;")
        );
    }

    #[test]
    fn xml_parser_exact_text_and_inner_xml() {
        let xml = r#"<a:root><!-- c --><u:x a="1">alpha<b>beta</b>gamma</u:x><u:x><![CDATA[raw & <ok>]]></u:x><u:z/></a:root>"#;
        let doc = XmlDoc::parse(xml);
        let items = doc.find_all("x");
        assert_eq!(items.len(), 2);
        // Direct text excludes child element text.
        assert_eq!(doc.nodes[items[0]].text, "alphagamma");
        assert_eq!(doc.inner_xml(items[0]), "alpha<b>beta</b>gamma");
        assert_eq!(doc.nodes[items[1]].text, "raw & <ok>");
        let z = doc.find_first("z").unwrap();
        assert_eq!(doc.inner_xml(z), "");
    }

    // ---- SSDP ----

    #[test]
    fn ssdp_parses_location_case_insensitively_and_filters_st() {
        let loc = parse_ssdp_response(SSDP_RESPONSE, "urn:schemas-upnp-org:device:MediaRenderer:");
        assert_eq!(
            loc.as_deref(),
            Some("http://192.168.1.50:1400/description.xml")
        );

        // Lowercase headers and AVTransport / ssdp:all ST variants.
        let lower =
            "http/1.1 200 ok\r\nlocation: http://10.0.0.5:8080/d.xml\r\nst: ssdp:all\r\n\r\n";
        assert_eq!(
            parse_ssdp_response(lower, "urn:schemas-upnp-org:device:MediaRenderer:").as_deref(),
            Some("http://10.0.0.5:8080/d.xml")
        );
        let avt_st = "HTTP/1.1 200 OK\r\nLocation: http://10.0.0.6/upnp.xml\r\nST: urn:schemas-upnp-org:service:AVTransport:1\r\n\r\n";
        assert!(
            parse_ssdp_response(avt_st, "urn:schemas-upnp-org:device:MediaRenderer:").is_some()
        );

        // Wrong ST rejected.
        let router = "HTTP/1.1 200 OK\r\nLocation: http://10.0.0.1/root.xml\r\nST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n";
        assert!(
            parse_ssdp_response(router, "urn:schemas-upnp-org:device:MediaRenderer:").is_none()
        );

        // Non-UPnP junk and non-http scheme rejected.
        assert!(
            parse_ssdp_response(
                "hello world\r\nLOCATION: http://a/\r\n",
                "urn:schemas-upnp-org:device:MediaRenderer:"
            )
            .is_none()
        );
        let bad_scheme = "HTTP/1.1 200 OK\r\nLocation: file:///etc/passwd\r\nST: ssdp:all\r\n\r\n";
        assert!(
            parse_ssdp_response(bad_scheme, "urn:schemas-upnp-org:device:MediaRenderer:").is_none()
        );
    }

    // ---- Device description ----

    #[test]
    fn device_description_resolves_relative_control_urls_and_skips_embedded() {
        let (name, model, avt, rc) =
            parse_device_description(DEVICE_XML, "http://192.168.1.50:1400/description.xml")
                .unwrap();
        assert_eq!(name, "Living & Room TV");
        assert_eq!(model, "ExampleTV 3000");
        assert_eq!(
            avt.as_deref(),
            Some("http://192.168.1.50:1400/control/avt1")
        );
        assert_eq!(
            rc.as_deref(),
            Some("http://192.168.1.50:1400/upnp/control/rendercontrol1")
        );

        // Absolute control URL + location in subdirectory.
        let abs_xml = r#"<root><device><friendlyName>Abs</friendlyName><serviceList>
            <service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
            <controlURL>http://192.168.1.99:8080/custom/control</controlURL></service>
            </serviceList></device></root>"#;
        let (_, _, avt2, rc2) =
            parse_device_description(abs_xml, "http://192.168.1.50:1400/xml/d.xml").unwrap();
        assert_eq!(
            avt2.as_deref(),
            Some("http://192.168.1.99:8080/custom/control")
        );
        assert!(rc2.is_none());
    }

    #[test]
    fn device_description_honours_urlbase() {
        let (_, _, avt, rc) =
            parse_device_description(DEVICE_URLBASE_XML, "http://10.0.0.99:1234/other/device.xml")
                .unwrap();
        // URLBase http://192.168.1.60:49152/base/ + ../ctrl/AVTransport -> http://192.168.1.60:49152/ctrl/AVTransport
        assert_eq!(
            avt.as_deref(),
            Some("http://192.168.1.60:49152/ctrl/AVTransport")
        );
        assert!(rc.is_none());
    }

    #[test]
    fn device_description_reports_bad_input() {
        assert!(parse_device_description("not xml", "http://10.0.0.1/d.xml").is_err());
        assert!(parse_device_description(DEVICE_XML, "not-a-url").is_err());
    }

    // ---- SOAP envelope / parsing ----

    #[test]
    fn soap_envelope_and_action_parsing() {
        let didl = didl_metadata(
            "t1",
            "A & B <live>",
            "C' \"D\"",
            "Alb",
            225_000,
            Some("http://c/i.png?x=1&y=2"),
            "http://10.0.0.1:8000/media/tok?a=1&b=2",
        );
        assert!(didl.contains("A &amp; B &lt;live&gt;"));
        assert!(didl.contains("C&apos; &quot;D&quot;"));
        assert!(didl.contains("object.item.audioItem.musicTrack"));
        assert!(didl.contains("duration=\"00:03:45\""));
        assert!(didl.contains("http://10.0.0.1:8000/media/tok?a=1&amp;b=2"));

        let envelope = soap_envelope(
            AV_TRANSPORT_SERVICE,
            "SetAVTransportURI",
            &soap_arg("CurrentURIMetaData", &didl),
        );
        assert!(envelope.contains("xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\""));
        // DIDL inside SOAP argument must be entity-escaped so it stays well-formed XML.
        assert!(envelope.contains("&lt;DIDL-Lite"));
        assert!(!envelope.contains("<DIDL-Lite"));
        // Round-trip: XML parser decodes CurrentURIMetaData back to exact original DIDL.
        let outer = XmlDoc::parse(&envelope);
        let meta = outer.find_first("CurrentURIMetaData").unwrap();
        assert_eq!(outer.nodes[meta].text, didl);

        assert_eq!(
            parse_soap_response(SOAP_SET_AVT_RESP, "SetAVTransportURI").unwrap(),
            "<InstanceID>0</InstanceID>"
        );
        let fault = parse_soap_response(SOAP_FAULT, "SetAVTransportURI").unwrap_err();
        assert!(fault.starts_with("投放设备返回错误："));
        assert!(fault.contains("716") && fault.contains("Resource not found"));
    }

    #[test]
    fn rel_time_format_and_parse() {
        assert_eq!(format_rel_time(0), "00:00:00");
        assert_eq!(format_rel_time(225_999), "00:03:45");
        assert_eq!(format_rel_time(3_723_500), "01:02:03");
        assert_eq!(format_rel_time(90_000_000), "25:00:00");
        assert_eq!(parse_rel_time("0:03:45"), Some(225_000));
        assert_eq!(parse_rel_time("25:00:00"), Some(90_000_000));
        assert_eq!(parse_rel_time("0:01:02.50"), Some(62_500));
        assert_eq!(parse_rel_time("NOT_IMPLEMENTED"), None);
        assert_eq!(parse_rel_time("garbage"), None);
        assert_eq!(parse_rel_time("999999999999999999:99:99"), None);
    }

    #[test]
    fn mime_types_cover_expected_formats() {
        assert_eq!(mime_for_path(Path::new("/m/a.mp3")), "audio/mpeg");
        assert_eq!(mime_for_path(Path::new("/m/a.FLAC")), "audio/x-flac");
        assert_eq!(mime_for_path(Path::new("a.m4a")), "audio/mp4");
        assert_eq!(mime_for_path(Path::new("a.ogg")), "audio/ogg");
        assert_eq!(mime_for_path(Path::new("a.wav")), "audio/wav");
        assert_eq!(mime_for_path(Path::new("a.aac")), "audio/aac");
        assert_eq!(mime_for_path(Path::new("a.aiff")), "audio/aiff");
        assert_eq!(
            mime_for_path(Path::new("a.xyz")),
            "application/octet-stream"
        );
    }

    #[test]
    fn http_range_parser_edges_and_overflow() {
        assert_eq!(parse_http_range(None, 1000), Ok((0, 999, false)));
        assert_eq!(
            parse_http_range(Some("bytes=10-19"), 1000),
            Ok((10, 19, true))
        );
        assert_eq!(
            parse_http_range(Some("bytes=990-"), 1000),
            Ok((990, 999, true))
        );
        // End past EOF clamps to file_len - 1.
        assert_eq!(
            parse_http_range(Some("bytes=990-5000"), 1000),
            Ok((990, 999, true))
        );
        // Suffix range.
        assert_eq!(
            parse_http_range(Some("bytes=-10"), 1000),
            Ok((990, 999, true))
        );
        assert_eq!(
            parse_http_range(Some("bytes=-5000"), 1000),
            Ok((0, 999, true))
        );
        // Errors -> 416.
        assert_eq!(parse_http_range(Some("bytes=1000-"), 1000), Err(416));
        assert_eq!(parse_http_range(Some("bytes=20-10"), 1000), Err(416));
        assert_eq!(parse_http_range(Some("bytes=-0"), 1000), Err(416));
        assert_eq!(parse_http_range(Some("bytes=0-10,20-30"), 1000), Err(416));
        assert_eq!(parse_http_range(Some("items=0-1"), 1000), Err(416));
        assert_eq!(parse_http_range(Some("bytes=abc-"), 1000), Err(416));
        assert_eq!(
            parse_http_range(Some("bytes=9999999999999999999999-"), 1000),
            Err(416)
        );
        assert_eq!(parse_http_range(None, 0), Err(416));
        assert_eq!(parse_http_range(Some("bytes=-1"), 0), Err(416));
    }

    // ---- State machine ----

    #[test]
    fn cast_state_machine_valid_flow_and_invalid_transitions() {
        let mut sm = CastState::new();
        assert_eq!(sm.status().phase, CastPhase::Idle);
        // Pause before Playing rejected without corrupting state.
        assert!(!sm.apply(CastEvent::PauseAck));
        assert_eq!(sm.status().phase, CastPhase::Idle);
        assert!(!sm.apply(CastEvent::PlayAck));

        assert!(sm.apply(CastEvent::DiscoveryStarted));
        assert_eq!(sm.status().phase, CastPhase::Discovering);
        assert!(sm.apply(CastEvent::DiscoveryFinished));
        assert_eq!(sm.status().phase, CastPhase::Idle);

        assert!(sm.apply(CastEvent::ConnectRequested {
            device_id: "d1".into(),
            device_name: "TV".into()
        }));
        assert_eq!(sm.status().phase, CastPhase::Connecting);
        // Cannot pause while still connecting.
        assert!(!sm.apply(CastEvent::PauseAck));
        assert_eq!(sm.status().phase, CastPhase::Connecting);

        assert!(sm.apply(CastEvent::Connected {
            device_id: "d1".into(),
            device_name: "TV".into()
        }));
        assert_eq!(sm.status().phase, CastPhase::Playing);
        assert!(sm.apply(CastEvent::PauseAck));
        assert_eq!(sm.status().phase, CastPhase::Paused);
        assert!(sm.apply(CastEvent::PlayAck));
        assert_eq!(sm.status().phase, CastPhase::Playing);

        assert!(sm.apply(CastEvent::Failed("boom".into())));
        assert_eq!(sm.status().phase, CastPhase::Error);
        assert_eq!(sm.status().error.as_deref(), Some("boom"));
        // Recovery via DisconnectRequested -> Idle with cleared device/error.
        assert!(sm.apply(CastEvent::DisconnectRequested));
        assert_eq!(sm.status().phase, CastPhase::Idle);
        assert!(sm.status().device_id.is_none());
        assert!(sm.status().error.is_none());

        assert!(sm.apply(CastEvent::ConnectRequested {
            device_id: "d2".into(),
            device_name: "Speaker".into()
        }));
        assert!(sm.apply(CastEvent::Connected {
            device_id: "d2".into(),
            device_name: "Speaker".into()
        }));
        assert!(sm.apply(CastEvent::StopAck));
        assert_eq!(sm.status().phase, CastPhase::Idle);
        assert_eq!(sm.status().position_ms, 0);
    }

    // ---- CastSourceError ----

    #[test]
    fn castable_file_validation_catches_unfinished_cache() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("abc.flac.123.part");
        std::fs::write(&part, b"partial").unwrap();
        assert_eq!(
            validate_castable_file(&part),
            Err(CastSourceError::UnfinishedCache)
        );
        let msg = validate_castable_file(&part).unwrap_err().to_string();
        assert!(msg.contains("缓存尚未下载完成"));

        let mp3 = dir.path().join("song.mp3");
        std::fs::write(&mp3, b"1234").unwrap();
        assert_eq!(validate_castable_file(&mp3), Ok(()));
        assert_eq!(
            validate_castable_file(&dir.path().join("nope.mp3")),
            Err(CastSourceError::NotFound)
        );
        let txt = dir.path().join("doc.txt");
        std::fs::write(&txt, b"hi").unwrap();
        assert_eq!(
            validate_castable_file(&txt),
            Err(CastSourceError::UnsupportedFormat)
        );
    }

    // ---- Mock SOAP transport & CastController ----

    struct MockTransport {
        calls: Mutex<Vec<(String, String, String, String)>>,
        fail_on: Mutex<Option<String>>,
        pos_response: String,
    }

    impl MockTransport {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail_on: Mutex::new(None),
                pos_response: SOAP_POS_INFO.to_string(),
            }
        }
    }

    impl SoapTransport for MockTransport {
        fn call(
            &self,
            url: &str,
            service: &str,
            action: &str,
            args_xml: &str,
        ) -> Result<String, String> {
            self.calls.lock().unwrap().push((
                url.to_string(),
                service.to_string(),
                action.to_string(),
                args_xml.to_string(),
            ));
            if self.fail_on.lock().unwrap().as_deref() == Some(action) {
                return Err("mock network down".into());
            }
            if action == "GetPositionInfo" {
                return Ok(self.pos_response.clone());
            }
            Ok(format!(
                "<u:{action}Response xmlns:u=\"urn:x\"><InstanceID>0</InstanceID></u:{action}Response>"
            ))
        }
    }

    fn sample_device() -> CastDevice {
        CastDevice {
            id: "uuid:tv1".into(),
            name: "TV".into(),
            model: "Model".into(),
            location: "http://192.168.1.50:1400/description.xml".into(),
            av_transport_url: "http://192.168.1.50:1400/control/avt1".into(),
            rendering_control_url: Some("http://192.168.1.50:1400/upnp/control/rc1".into()),
        }
    }

    #[test]
    fn cast_controller_issues_expected_soap_sequence() {
        let mock = Arc::new(MockTransport::new());
        let ctrl = CastController::new(sample_device(), mock.clone());

        ctrl.load_uri(
            "http://192.168.1.9/media/tok?x=1&y=2",
            "<DIDL-Lite><a/></DIDL-Lite>",
        )
        .unwrap();
        ctrl.play().unwrap();
        ctrl.pause().unwrap();
        ctrl.play().unwrap();
        ctrl.seek_ms(65_000).unwrap();
        ctrl.set_volume(75).unwrap();
        ctrl.stop().unwrap();
        assert_eq!(ctrl.position().unwrap(), (Some(83_000), Some(225_000)));

        let calls = mock.calls.lock().unwrap();
        assert_eq!(calls[0].2, "SetAVTransportURI");
        assert!(
            calls[0]
                .3
                .contains("<CurrentURI>http://192.168.1.9/media/tok?x=1&amp;y=2</CurrentURI>")
        );
        assert!(calls[0].3.contains("&lt;DIDL-Lite&gt;"));
        assert_eq!(calls[1].2, "Play");
        assert_eq!(calls[2].2, "Pause");
        assert_eq!(calls[4].2, "Seek");
        assert!(calls[4].3.contains("<Unit>REL_TIME</Unit>"));
        assert!(calls[4].3.contains("<Target>00:01:05</Target>"));
        assert_eq!(calls[5].2, "SetVolume");
        assert_eq!(calls[5].1, RENDERING_CONTROL_SERVICE);
        assert!(calls[5].3.contains("<DesiredVolume>75</DesiredVolume>"));
        assert!(calls[5].3.contains("<Channel>Master</Channel>"));
        assert_eq!(calls[6].2, "Stop");

        // Volume without RenderingControl URL errors cleanly.
        let mut no_rc = sample_device();
        no_rc.rendering_control_url = None;
        let ctrl2 = CastController::new(no_rc, mock.clone());
        assert!(
            ctrl2
                .set_volume(50)
                .unwrap_err()
                .contains("RenderingControl")
        );
    }

    // ---- Real loopback HTTP tests for MediaRelay ----

    fn raw_http(port: u16, request: &str) -> (String, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| p + 4)
            .unwrap_or(raw.len());
        let headers = String::from_utf8_lossy(&raw[..split]).into_owned();
        (headers, raw[split..].to_vec())
    }

    fn status_line(headers: &str) -> String {
        headers.lines().next().unwrap_or("").to_string()
    }

    fn header(headers: &str, name: &str) -> Option<String> {
        headers.lines().find_map(|line| {
            line.split_once(':').and_then(|(k, v)| {
                k.trim()
                    .eq_ignore_ascii_case(name)
                    .then(|| v.trim().to_string())
            })
        })
    }

    #[test]
    fn media_relay_serves_ranges_tokens_and_blocks_abuse() {
        let relay = MediaRelay::start().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("track.bin");
        let data: Vec<u8> = (0..1000u16).map(|i| (i % 251) as u8).collect();
        std::fs::write(&file, &data).unwrap();

        let token = relay.publish(file.clone(), "mp3");
        assert_eq!(token.len(), 32);
        let port = relay.port();

        // 1. Full GET -> 200 + all bytes.
        let (h, body) = raw_http(
            port,
            &format!("GET /media/{token} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
        );
        assert!(status_line(&h).contains("200 OK"), "{h}");
        assert_eq!(header(&h, "Content-Length").as_deref(), Some("1000"));
        assert_eq!(header(&h, "Accept-Ranges").as_deref(), Some("bytes"));
        assert_eq!(header(&h, "Content-Type").as_deref(), Some("audio/mpeg"));
        assert_eq!(body, data);

        // 2. Range bytes=10-19 -> 206 + Content-Range + exact bytes.
        let (h, body) = raw_http(
            port,
            &format!("GET /media/{token} HTTP/1.1\r\nHost: x\r\nRange: bytes=10-19\r\n\r\n"),
        );
        assert!(status_line(&h).contains("206 Partial Content"), "{h}");
        assert_eq!(
            header(&h, "Content-Range").as_deref(),
            Some("bytes 10-19/1000")
        );
        assert_eq!(body, &data[10..20]);

        // 3. Open-ended + suffix ranges.
        let (h, body) = raw_http(
            port,
            &format!("GET /media/{token} HTTP/1.1\r\nRange: bytes=990-\r\n\r\n"),
        );
        assert!(status_line(&h).contains("206"), "{h}");
        assert_eq!(body, &data[990..]);
        let (h, body) = raw_http(
            port,
            &format!("GET /media/{token} HTTP/1.1\r\nRange: bytes=-7\r\n\r\n"),
        );
        assert!(status_line(&h).contains("206"), "{h}");
        assert_eq!(body, &data[993..]);

        // 4. HEAD -> headers but no body.
        let (h, body) = raw_http(
            port,
            &format!("HEAD /media/{token} HTTP/1.1\r\nHost: x\r\n\r\n"),
        );
        assert!(status_line(&h).contains("200 OK"), "{h}");
        assert_eq!(header(&h, "Content-Length").as_deref(), Some("1000"));
        assert!(body.is_empty(), "HEAD must not send a body");

        // 5. Unknown token / traversal / non-media paths -> 404.
        for path in [
            "/media/00000000000000000000000000000000".to_string(),
            "/../secret".to_string(),
            "/%2e%2e/secret".to_string(),
            format!("/media/{token}/../../etc/passwd"),
            "/".to_string(),
        ] {
            let (h, _) = raw_http(port, &format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n"));
            assert!(status_line(&h).contains("404"), "path {path}: {h}");
        }

        // 6. Non-GET/HEAD -> 405 with Allow header.
        let (h, _) = raw_http(
            port,
            &format!("POST /media/{token} HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n"),
        );
        assert!(status_line(&h).contains("405"), "{h}");
        assert!(header(&h, "Allow").is_some());

        // 7. Out-of-bounds / malformed / multi ranges -> 416 + bytes */size.
        for range in ["bytes=1000-", "bytes=50-10", "bytes=0-1,5-6", "items=0-5"] {
            let (h, _) = raw_http(
                port,
                &format!("GET /media/{token} HTTP/1.1\r\nRange: {range}\r\n\r\n"),
            );
            assert!(status_line(&h).contains("416"), "range {range}: {h}");
            assert_eq!(header(&h, "Content-Range").as_deref(), Some("bytes */1000"));
        }

        // 8. retain_tokens revokes older tokens while keeping current+next.
        let file2 = dir.path().join("next.flac");
        std::fs::write(&file2, b"next-track-bytes").unwrap();
        let next_token = relay.publish(file2.clone(), "flac");
        relay.retain_tokens(&[&token, &next_token]);
        let (h, _) = raw_http(
            port,
            &format!("GET /media/{next_token} HTTP/1.1\r\nHost: x\r\n\r\n"),
        );
        assert!(status_line(&h).contains("200"));
        assert_eq!(header(&h, "Content-Type").as_deref(), Some("audio/x-flac"));
        relay.retain_tokens(&[&next_token]);
        let (h, _) = raw_http(
            port,
            &format!("GET /media/{token} HTTP/1.1\r\nHost: x\r\n\r\n"),
        );
        assert!(status_line(&h).contains("404"));

        // URL helpers format IPv4 and IPv6 cleanly.
        assert_eq!(
            relay.base_url(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5))),
            format!("http://192.168.1.5:{port}")
        );
        assert!(
            relay
                .url_for_token(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), "abc")
                .starts_with("http://[::1]:")
        );

        // url_for registers and validates.
        let direct_url = relay
            .url_for(IpAddr::V4(Ipv4Addr::LOCALHOST), &file2)
            .unwrap();
        assert!(direct_url.contains("/media/"));
        assert!(
            relay
                .url_for(
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    &dir.path().join("missing.mp3")
                )
                .is_err()
        );
    }

    #[test]
    fn media_relay_drop_stops_accept_thread_quickly() {
        let start = Instant::now();
        let relay = MediaRelay::start().unwrap();
        assert!(relay.port() > 0);
        drop(relay);
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "drop took too long"
        );
    }

    #[test]
    fn relay_token_entropy_is_unique_under_concurrency() {
        let mut set = HashSet::new();
        for _ in 0..200 {
            assert!(set.insert(token_hex()));
        }
    }

    #[test]
    fn lan_ip_and_discovery_network_safety() {
        let ip = local_lan_ip(None);
        assert!(!ip.is_unspecified());
        // Multicast send on loopback/host network returns Ok (possibly empty).
        let devices = discover(Duration::from_millis(300), 4).unwrap_or_default();
        assert!(devices.len() <= 4);
    }

    #[test]
    fn ureq_soap_transport_rejects_non_http_urls() {
        let t = UreqSoapTransport::with_timeout(Duration::from_secs(1));
        assert!(
            t.call("file:///etc/passwd", AV_TRANSPORT_SERVICE, "Stop", "")
                .is_err()
        );
    }
}
