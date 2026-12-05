#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFeedItem {
    pub title: String,
    pub link: String,
    pub date_display: String,
    pub timestamp: i64,
}

/// Extract canonical `host` or `host:port` from an HTTP(S) URL for network permission matching.
pub fn extract_host_port(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?.trim();
    if authority.is_empty() {
        return None;
    }
    let host_part = authority.rsplit('@').next().unwrap_or(authority);
    if host_part.starts_with('[') {
        let end = host_part.find(']')?;
        let host = &host_part[1..end];
        let after = &host_part[end + 1..];
        let port = after.strip_prefix(':');
        return match port {
            Some(p) if !p.is_empty() => Some(format!("{}:{}", host.to_ascii_lowercase(), p)),
            _ => Some(host.to_ascii_lowercase()),
        };
    }
    let mut parts = host_part.splitn(2, ':');
    let host = parts.next()?.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    match parts.next() {
        Some(port) if !port.is_empty() => Some(format!("{host}:{port}")),
        _ => Some(host),
    }
}

/// Extract `scheme://host[:port]` for favicon lookup.
pub fn extract_origin(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next()?.trim();
    if authority.is_empty() {
        return None;
    }
    let host_part = authority.rsplit('@').next().unwrap_or(authority);
    Some(format!("{scheme}://{host_part}"))
}

/// Parse RSS 2.0, RDF/RSS 1.0, or Atom 1.0 XML into normalized feed items.
pub fn parse_feed(xml: &str, fallback_now: i64) -> Vec<ParsedFeedItem> {
    let is_atom = xml.contains("<entry") && !xml.contains("<item");
    let blocks = if is_atom {
        extract_blocks(xml, "entry")
    } else {
        extract_blocks(xml, "item")
    };

    let mut items = Vec::with_capacity(blocks.len());
    for block in blocks {
        let title = extract_tag_text(&block, "title").unwrap_or_default();
        let link = if is_atom {
            extract_atom_link(&block).or_else(|| extract_tag_text(&block, "link"))
        } else {
            extract_tag_text(&block, "link").or_else(|| extract_atom_link(&block))
        }
        .unwrap_or_default();

        if title.is_empty() && link.is_empty() {
            continue;
        }

        let raw_date = extract_tag_text(&block, "pubDate")
            .or_else(|| extract_tag_text(&block, "published"))
            .or_else(|| extract_tag_text(&block, "updated"))
            .or_else(|| extract_tag_text(&block, "dc:date"))
            .unwrap_or_default();

        let (timestamp, date_display) = parse_date_string(&raw_date, fallback_now);
        items.push(ParsedFeedItem {
            title,
            link,
            date_display,
            timestamp,
        });
    }
    items
}

fn extract_blocks(xml: &str, tag: &str) -> Vec<String> {
    let open_prefix = format!("<{tag}");
    let close_tag = format!("</{tag}>");
    let mut blocks = Vec::new();
    let mut cursor = 0;

    while let Some(rel_start) = xml[cursor..].find(&open_prefix) {
        let start = cursor + rel_start;
        let after_name = start + open_prefix.len();
        let next_char = xml[after_name..].chars().next();
        if !matches!(next_char, Some('>') | Some(' ') | Some('\t') | Some('\n') | Some('\r')) {
            cursor = after_name;
            continue;
        }
        let Some(rel_gt) = xml[after_name..].find('>') else {
            break;
        };
        let body_start = after_name + rel_gt + 1;
        let Some(rel_end) = xml[body_start..].find(&close_tag) else {
            break;
        };
        let body_end = body_start + rel_end;
        blocks.push(xml[body_start..body_end].to_string());
        cursor = body_end + close_tag.len();
    }
    blocks
}

fn extract_tag_text(block: &str, tag: &str) -> Option<String> {
    let open_prefix = format!("<{tag}");
    let close_tag = format!("</{tag}>");
    let mut cursor = 0;
    while let Some(rel_start) = block[cursor..].find(&open_prefix) {
        let start = cursor + rel_start;
        let after_name = start + open_prefix.len();
        let next_char = block[after_name..].chars().next();
        if !matches!(next_char, Some('>') | Some(' ') | Some('\t') | Some('\n') | Some('\r')) {
            cursor = after_name;
            continue;
        }
        let rel_gt = block[after_name..].find('>')?;
        if block[after_name..after_name + rel_gt].trim_end().ends_with('/') {
            cursor = after_name + rel_gt + 1;
            continue;
        }
        let body_start = after_name + rel_gt + 1;
        let rel_end = block[body_start..].find(&close_tag)?;
        let raw = &block[body_start..body_start + rel_end];
        return Some(clean_xml_text(raw));
    }
    None
}

fn extract_atom_link(block: &str) -> Option<String> {
    let mut fallback: Option<String> = None;
    let mut cursor = 0;
    while let Some(rel_start) = block[cursor..].find("<link") {
        let start = cursor + rel_start;
        let after = start + "<link".len();
        if !matches!(
            block[after..].chars().next(),
            Some(' ') | Some('\t') | Some('\n') | Some('\r') | Some('>')
        ) {
            cursor = after;
            continue;
        }
        let Some(rel_gt) = block[after..].find('>') else {
            break;
        };
        let attrs = &block[after..after + rel_gt];
        if let Some(href) = extract_attr(attrs, "href") {
            let rel = extract_attr(attrs, "rel");
            if rel.as_deref() == Some("alternate") || rel.is_none() {
                return Some(href);
            }
            if fallback.is_none() {
                fallback = Some(href);
            }
        }
        cursor = after + rel_gt + 1;
    }
    fallback
}

fn extract_attr(attrs: &str, name: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let needle = format!("{name}={quote}");
        if let Some(idx) = attrs.find(&needle) {
            let val_start = idx + needle.len();
            if let Some(val_end) = attrs[val_start..].find(quote) {
                return Some(decode_xml_entities(attrs[val_start..val_start + val_end].trim()));
            }
        }
    }
    None
}

fn clean_xml_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        return inner.trim().to_string();
    }
    decode_xml_entities(trimmed)
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            let entity = &after_amp[..semi];
            if let Some(ch) = decode_entity(entity) {
                out.push(ch);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
        }
        _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
        _ => None,
    }
}

/// Parse RFC 2822 or ISO 8601 / RFC 3339 date strings into (unix_seconds, "YYYY-MM-DD HH:MM:SS").
pub fn parse_date_string(raw: &str, fallback_now: i64) -> (i64, String) {
    let s = raw.trim();
    if let Some(ts) = parse_iso8601(s).or_else(|| parse_rfc2822(s)) {
        return (ts, format_unix_utc(ts));
    }
    (fallback_now, format_unix_utc(fallback_now))
}

fn parse_iso8601(s: &str) -> Option<i64> {
    // Expects YYYY-MM-DD[T| ][HH:MM[:SS]][.frac][Z|+HH:MM|-HH:MM]
    if s.len() < 10 || s.as_bytes().get(4) != Some(&b'-') || s.as_bytes().get(7) != Some(&b'-') {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    if s.len() == 10 {
        return ymd_hms_to_unix(year, month, day, 0, 0, 0);
    }
    let sep = s.as_bytes()[10];
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let time_and_tz = &s[11..];
    let (time_part, tz_offset_secs) = split_iso_tz(time_and_tz);
    let time_main = time_part.split('.').next().unwrap_or(time_part);
    let mut parts = time_main.split(':');
    let hour: u32 = parts.next()?.parse().ok()?;
    let min: u32 = parts.next()?.parse().ok()?;
    let sec: u32 = parts.next().unwrap_or("0").parse().ok()?;
    let utc = ymd_hms_to_unix(year, month, day, hour, min, sec)?;
    Some(utc - tz_offset_secs)
}

fn split_iso_tz(s: &str) -> (&str, i64) {
    if let Some(stripped) = s.strip_suffix('Z').or_else(|| s.strip_suffix('z')) {
        return (stripped, 0);
    }
    if let Some(idx) = s.rfind(['+', '-']) {
        if idx >= 5 {
            let tz = &s[idx..];
            if let Some(offset) = parse_tz_offset(tz) {
                return (&s[..idx], offset);
            }
        }
    }
    (s, 0)
}

fn parse_rfc2822(s: &str) -> Option<i64> {
    // e.g. "Tue, 10 Mar 2026 08:30:00 +0800" or "10 Mar 2026 08:30:00 GMT"
    let without_dow = match s.split_once(',') {
        Some((_, rest)) => rest.trim(),
        None => s,
    };
    let tokens: Vec<&str> = without_dow.split_whitespace().collect();
    if tokens.len() < 4 {
        return None;
    }
    let day: u32 = tokens[0].parse().ok()?;
    let month: u32 = match tokens[1].to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let mut year: i64 = tokens[2].parse().ok()?;
    if year < 100 {
        year += if year >= 70 { 1900 } else { 2000 };
    }
    let mut tparts = tokens[3].split(':');
    let hour: u32 = tparts.next()?.parse().ok()?;
    let min: u32 = tparts.next()?.parse().ok()?;
    let sec: u32 = tparts.next().unwrap_or("0").parse().ok()?;
    let tz_offset = tokens.get(4).and_then(|t| parse_tz_offset(t)).unwrap_or(0);
    let utc = ymd_hms_to_unix(year, month, day, hour, min, sec)?;
    Some(utc - tz_offset)
}

fn parse_tz_offset(tz: &str) -> Option<i64> {
    if tz.eq_ignore_ascii_case("GMT") || tz.eq_ignore_ascii_case("UTC") || tz.eq_ignore_ascii_case("Z") {
        return Some(0);
    }
    let sign = match tz.as_bytes().first()? {
        b'+' => 1_i64,
        b'-' => -1_i64,
        _ => return None,
    };
    let digits: String = tz[1..].chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() != 4 {
        return None;
    }
    let hours: i64 = digits[0..2].parse().ok()?;
    let mins: i64 = digits[2..4].parse().ok()?;
    Some(sign * (hours * 3600 + mins * 60))
}

fn ymd_hms_to_unix(year: i64, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86400 + hour as i64 * 3600 + min as i64 * 60 + sec as i64)
}

// Howard Hinnant's civil-from-days / days-from-civil algorithm (UTC).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + if m <= 2 { 1 } else { 0 }, m as u32, d as u32)
}

pub fn format_unix_utc(ts: i64) -> String {
    let days = ts.div_euclid(86400);
    let secs = ts.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let h = secs / 3600;
    let min = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rss2_and_cdata_items() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
  <channel>
    <title>V2EX</title>
    <item>
      <title><![CDATA[Rust & WASM Notes]]></title>
      <link>https://www.v2ex.com/t/12345</link>
      <pubDate>Thu, 05 Dec 2026 04:30:00 +0000</pubDate>
    </item>
    <item>
      <title>Entity &amp; Title</title>
      <link>https://www.v2ex.com/t/12346</link>
      <pubDate>Thu, 05 Dec 2026 12:30:00 +0800</pubDate>
    </item>
  </channel>
</rss>"#;
        let items = parse_feed(xml, 100);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Rust & WASM Notes");
        assert_eq!(items[0].link, "https://www.v2ex.com/t/12345");
        assert_eq!(items[1].title, "Entity & Title");
        assert_eq!(items[0].timestamp, items[1].timestamp);
        assert_eq!(items[0].date_display, "2026-12-05 04:30:00");
    }

    #[test]
    fn parses_atom_entries() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>GitHub Blog</title>
  <entry>
    <title>Release 2.5.2</title>
    <link rel="alternate" href="https://github.blog/release-252"/>
    <published>2026-12-05T04:00:00Z</published>
  </entry>
</feed>"#;
        let items = parse_feed(xml, 0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Release 2.5.2");
        assert_eq!(items[0].link, "https://github.blog/release-252");
        assert_eq!(items[0].date_display, "2026-12-05 04:00:00");
    }

    #[test]
    fn extracts_host_port_and_origin() {
        assert_eq!(
            extract_host_port("https://RSSHub.app:8443/v2ex/hot"),
            Some("rsshub.app:8443".to_string())
        );
        assert_eq!(
            extract_host_port("https://blog.example.com/feed.xml"),
            Some("blog.example.com".to_string())
        );
        assert_eq!(
            extract_origin("https://blog.example.com:8080/feed.xml"),
            Some("https://blog.example.com:8080".to_string())
        );
    }
}
