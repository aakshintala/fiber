use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};

pub(super) fn fs_canonical(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

pub(super) fn nearest_directory(entry: &str, root: &Path, bounded: bool) -> PathBuf {
    let root = fs_canonical(root).unwrap_or_else(|| root.to_path_buf());
    let candidate = Path::new(entry);
    let mut current = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    loop {
        if let Some(canonical) = fs_canonical(&current)
            && canonical.is_dir()
            && (if bounded {
                canonical.starts_with(&root)
            } else {
                true
            })
        {
            return canonical;
        }
        if !current.pop() {
            break;
        }
    }
    root
}

pub(super) fn browser_children(path: &Path, root: Option<&Path>) -> Vec<PathBuf> {
    let Some(current) = fs_canonical(path).filter(|path| path.is_dir()) else {
        return Vec::new();
    };
    if root.is_some_and(|root| !current.starts_with(root)) {
        return Vec::new();
    }
    let mut children: Vec<PathBuf> = std::fs::read_dir(&current)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter_map(|path| fs_canonical(&path))
        .filter(|path| path.is_dir() && root.is_none_or(|root| path.starts_with(root)))
        .collect();
    children.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
    children
}

pub(super) const ORIGIN_GUIDANCE: &str = "Write the origin as a browser sends it, such as https://fiber.example.ts.net:8443: lowercase, and no path or default port.";

/// Whether `text` is exactly an origin serialized by a browser.
pub(super) fn valid_origin(text: &str) -> bool {
    let Some((scheme, authority)) = text.split_once("://") else {
        return false;
    };
    let default_port = match scheme {
        "http" => 80,
        "https" => 443,
        _ => return false,
    };
    if !authority
        .bytes()
        .all(|byte| !matches!(byte, b'/' | b'?' | b'#' | b'@'))
    {
        return false;
    }

    let port = if let Some(rest) = authority.strip_prefix('[') {
        let Some((literal, suffix)) = rest.split_once(']') else {
            return false;
        };
        if !valid_ipv6_literal(literal) {
            return false;
        }
        if suffix.is_empty() {
            None
        } else if let Some(port) = suffix.strip_prefix(':') {
            Some(port)
        } else {
            return false;
        }
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        if !valid_origin_host(host) {
            return false;
        }
        port
    };
    match port {
        None => true,
        Some(port_text) => {
            let Ok(port) = port_text.parse::<u16>() else {
                return false;
            };
            port != 0 && u32::from(port) != default_port && port.to_string() == port_text
        }
    }
}

pub(super) fn valid_origin_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.iter().any(|label| {
        label.is_empty()
            || !label.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte)
            })
    }) {
        return false;
    }
    let Some(last) = labels.last() else {
        return false;
    };
    if last.bytes().all(|byte| byte.is_ascii_digit())
        || last.starts_with("0x")
        || last.starts_with("0X")
    {
        return host.parse::<std::net::Ipv4Addr>().is_ok();
    }
    true
}

pub(super) fn valid_ipv6_literal(literal: &str) -> bool {
    literal
        .parse::<Ipv6Addr>()
        .is_ok_and(|address| ipv6_serialized(address) == literal)
}

pub(super) fn ipv6_serialized(address: Ipv6Addr) -> String {
    let segments = address.segments();
    let mut best_start = 8;
    let mut best_len = 0;
    for (start, segment) in segments.iter().enumerate() {
        if *segment != 0 {
            continue;
        }
        let len = segments
            .iter()
            .skip(start)
            .take_while(|segment| **segment == 0)
            .count();
        if len >= 2 && len > best_len {
            best_start = start;
            best_len = len;
        }
    }
    let mut out = String::new();
    for (index, segment) in segments.iter().enumerate() {
        if index == best_start {
            out.push_str("::");
            continue;
        }
        if best_start != 8 && (best_start..best_start + best_len).contains(&index) {
            continue;
        }
        if !out.is_empty() && !out.ends_with(':') {
            out.push(':');
        }
        out.push_str(&format!("{segment:x}"));
    }
    out
}
