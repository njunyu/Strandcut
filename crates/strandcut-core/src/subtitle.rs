//! Subtitle cue parsing/serialization: SRT and WebVTT.
//!
//! Pure text functions (no IO): the GUI reads/writes files, the
//! core converts. Parsing is tolerant because real-world files
//! are messy:
//!
//! - SRT: numeric index lines optional, `,` or `.` millisecond
//!   separator, hours optional, extra spaces around `-->`.
//! - WebVTT: `WEBVTT` header (with optional BOM / trailing
//!   text), cue identifiers, cue settings after the end time
//!   (`align:start position:0%` …) ignored, `NOTE` / `STYLE` /
//!   `REGION` blocks skipped.
//! - Inline styling is STRIPPED, not preserved: HTML-ish tags
//!   (`<i>`, `<b>`, `<font color=…>`, `<c.class>`, timestamp
//!   tags `<00:00:01.000>`), ASS override blocks (`{\an8}`),
//!   and entities `&amp;`/`&lt;`/`&gt;`/`&nbsp;` are decoded.
//!   Strandcut subtitle clips carry one style for the whole
//!   cue, so per-word styling has nowhere to live; the text
//!   itself (including line breaks) is kept verbatim.
//! - Cues with unparseable timing or empty text are skipped
//!   and counted in [`ParsedSubtitles::skipped`] so the caller
//!   can report them instead of silently losing lines.
//! - Output cues are sorted by start; overlapping cues are
//!   kept as-is on parse (the session layer resolves overlaps
//!   when placing clips, since one track cannot overlap).

/// One subtitle cue, timeline seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleCue {
    pub start_secs: f64,
    pub end_secs: f64,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedSubtitles {
    pub cues: Vec<SubtitleCue>,
    /// Blocks that looked like cues but could not be used.
    pub skipped: usize,
}

/// Which subtitle file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleFormat {
    Srt,
    WebVtt,
}

impl SubtitleFormat {
    pub fn extension(&self) -> &'static str {
        match self {
            SubtitleFormat::Srt => "srt",
            SubtitleFormat::WebVtt => "vtt",
        }
    }

    /// Guess from a file name's extension (case-insensitive).
    pub fn from_path(path: &std::path::Path) -> Option<SubtitleFormat> {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("srt") => Some(SubtitleFormat::Srt),
            Some("vtt") => Some(SubtitleFormat::WebVtt),
            _ => None,
        }
    }
}

/// Parse subtitle file text. Format is sniffed from content
/// (a `WEBVTT` header means WebVTT) unless the caller knows
/// better — sniffing wins because misnamed files are common.
pub fn parse_subtitles(text: &str) -> ParsedSubtitles {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.trim_start().starts_with("WEBVTT") {
        parse_vtt(text)
    } else {
        parse_srt(text)
    }
}

pub fn parse_srt(text: &str) -> ParsedSubtitles {
    let mut parsed = ParsedSubtitles::default();
    for block in split_blocks(text) {
        let mut lines = block.lines().skip_while(|l| l.trim().is_empty());
        let Some(first) = lines.next() else { continue };
        // Optional numeric index line.
        let timing_line =
            if first.trim().chars().all(|c| c.is_ascii_digit()) && !first.trim().is_empty() {
                match lines.next() {
                    Some(line) => line,
                    None => {
                        parsed.skipped += 1;
                        continue;
                    }
                }
            } else {
                first
            };
        let body: Vec<&str> = lines.collect();
        match parse_timing_line(timing_line) {
            Some((start, end)) => push_cue(&mut parsed, start, end, &body.join("\n")),
            None => parsed.skipped += 1,
        }
    }
    finish(parsed)
}

pub fn parse_vtt(text: &str) -> ParsedSubtitles {
    let mut parsed = ParsedSubtitles::default();
    for block in split_blocks(text) {
        let trimmed = block.trim_start();
        if trimmed.starts_with("WEBVTT")
            || trimmed.starts_with("NOTE")
            || trimmed.starts_with("STYLE")
            || trimmed.starts_with("REGION")
        {
            continue;
        }
        let mut lines = block.lines().skip_while(|l| l.trim().is_empty());
        let Some(first) = lines.next() else { continue };
        // Optional cue identifier line (anything without -->).
        let timing_line = if first.contains("-->") {
            first
        } else {
            match lines.next() {
                Some(line) if line.contains("-->") => line,
                _ => {
                    parsed.skipped += 1;
                    continue;
                }
            }
        };
        let body: Vec<&str> = lines.collect();
        match parse_timing_line(timing_line) {
            Some((start, end)) => push_cue(&mut parsed, start, end, &body.join("\n")),
            None => parsed.skipped += 1,
        }
    }
    finish(parsed)
}

fn finish(mut parsed: ParsedSubtitles) -> ParsedSubtitles {
    parsed
        .cues
        .sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    parsed
}

fn push_cue(parsed: &mut ParsedSubtitles, start: f64, end: f64, raw_text: &str) {
    let text = clean_cue_text(raw_text);
    if text.trim().is_empty() || end <= start || start < 0.0 {
        parsed.skipped += 1;
        return;
    }
    parsed.cues.push(SubtitleCue {
        start_secs: start,
        end_secs: end,
        text,
    });
}

/// Split into blank-line-separated blocks (CRLF tolerant).
fn split_blocks(text: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Blank line: \n followed by optional \r/spaces then \n.
        if bytes[i] == b'\n' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j] == b'\r' || bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'\n' {
                blocks.push(&text[start..i]);
                start = j + 1;
                i = start;
                continue;
            }
        }
        i += 1;
    }
    if start < text.len() {
        blocks.push(&text[start..]);
    }
    blocks
        .into_iter()
        .filter(|b| !b.trim().is_empty())
        .collect()
}

/// `HH:MM:SS,mmm --> HH:MM:SS,mmm` (settings after the end
/// time ignored). Hours and the millisecond part optional.
fn parse_timing_line(line: &str) -> Option<(f64, f64)> {
    let (start, rest) = line.split_once("-->")?;
    let start = parse_timestamp(start.trim())?;
    let end_token = rest.split_whitespace().next()?;
    let end = parse_timestamp(end_token.trim())?;
    Some((start, end))
}

fn parse_timestamp(token: &str) -> Option<f64> {
    let token = token.trim();
    let (hms, millis) = match token.rsplit_once([',', '.']) {
        Some((hms, frac)) if frac.chars().all(|c| c.is_ascii_digit()) && !frac.is_empty() => {
            // Millisecond field: pad/truncate to 3 digits.
            let mut digits = frac.to_string();
            while digits.len() < 3 {
                digits.push('0');
            }
            digits.truncate(3);
            (hms, digits.parse::<f64>().ok()? / 1000.0)
        }
        _ => (token, 0.0),
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let secs = match parts.as_slice() {
        [h, m, s] => {
            h.parse::<f64>().ok()? * 3600.0
                + m.parse::<f64>().ok()? * 60.0
                + s.parse::<f64>().ok()?
        }
        [m, s] => m.parse::<f64>().ok()? * 60.0 + s.parse::<f64>().ok()?,
        [s] => s.parse::<f64>().ok()?,
        _ => return None,
    };
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    Some(secs + millis)
}

/// Strip inline styling (see module docs) and normalize
/// whitespace: trailing spaces per line removed, leading/
/// trailing blank lines dropped, interior lines kept.
pub fn clean_cue_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => {
                // Tag: consume to '>' (or end). A lone '<' with
                // no close is kept as text.
                let mut tag = String::new();
                let mut closed = false;
                for next in chars.by_ref() {
                    if next == '>' {
                        closed = true;
                        break;
                    }
                    tag.push(next);
                    if tag.len() > 64 {
                        break;
                    }
                }
                if !closed {
                    out.push('<');
                    out.push_str(&tag);
                }
            }
            '{' => {
                // ASS override block {\...}: strip; a plain
                // brace that is not an override stays.
                if chars.peek() == Some(&'\\') {
                    for next in chars.by_ref() {
                        if next == '}' {
                            break;
                        }
                    }
                } else {
                    out.push(c);
                }
            }
            '&' => {
                let mut entity = String::new();
                let mut closed = false;
                for next in chars.by_ref() {
                    if next == ';' {
                        closed = true;
                        break;
                    }
                    if next.is_whitespace() || entity.len() > 10 {
                        entity.push(next);
                        break;
                    }
                    entity.push(next);
                }
                match (closed, entity.as_str()) {
                    (true, "amp") => out.push('&'),
                    (true, "lt") => out.push('<'),
                    (true, "gt") => out.push('>'),
                    (true, "nbsp") => out.push(' '),
                    (true, "quot") => out.push('"'),
                    _ => {
                        out.push('&');
                        out.push_str(&entity);
                        if closed {
                            out.push(';');
                        }
                    }
                }
            }
            _ => out.push(c),
        }
    }
    out.lines()
        .map(|line| line.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn format_timestamp(secs: f64, separator: char) -> String {
    let secs = secs.max(0.0);
    let total_ms = (secs * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_s = total_ms / 1000;
    format!(
        "{:02}:{:02}:{:02}{}{:03}",
        total_s / 3600,
        (total_s / 60) % 60,
        total_s % 60,
        separator,
        ms
    )
}

pub fn to_srt(cues: &[SubtitleCue]) -> String {
    let mut out = String::new();
    for (index, cue) in cues.iter().enumerate() {
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            index + 1,
            format_timestamp(cue.start_secs, ','),
            format_timestamp(cue.end_secs, ','),
            cue.text
        ));
    }
    out
}

pub fn to_vtt(cues: &[SubtitleCue]) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for cue in cues {
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            format_timestamp(cue.start_secs, '.'),
            format_timestamp(cue.end_secs, '.'),
            cue.text
        ));
    }
    out
}

pub fn serialize(cues: &[SubtitleCue], format: SubtitleFormat) -> String {
    match format {
        SubtitleFormat::Srt => to_srt(cues),
        SubtitleFormat::WebVtt => to_vtt(cues),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_srt_basic_multiline_and_tolerant() {
        let text = "1\n00:00:01,000 --> 00:00:03,500\n你好，世界\n第二行\n\n\
                    2\n00:00:04.000 --> 00:00:06.250\n<i>斜体</i> &amp; 符号\n\n\
                    00:01:00,000 --> 00:01:02,000\n无序号\n";
        let parsed = parse_subtitles(text);
        assert_eq!(parsed.skipped, 0);
        assert_eq!(parsed.cues.len(), 3);
        assert_eq!(parsed.cues[0].start_secs, 1.0);
        assert_eq!(parsed.cues[0].end_secs, 3.5);
        assert_eq!(parsed.cues[0].text, "你好，世界\n第二行");
        assert_eq!(parsed.cues[1].text, "斜体 & 符号");
        assert_eq!(parsed.cues[2].start_secs, 60.0);
    }

    #[test]
    fn parse_vtt_header_ids_settings_and_blocks() {
        let text = "\u{feff}WEBVTT - title\n\nNOTE\ncomment block\n\n\
                    STYLE\n::cue { color: lime }\n\n\
                    cue-1\n00:00:01.000 --> 00:00:03.000 align:start position:0%\n\
                    <c.yellow>黄色</c> <00:00:02.000>逐字\n\n\
                    00:04.500 --> 00:06.000\n{\\an8}顶部定位\n";
        let parsed = parse_subtitles(text);
        assert_eq!(parsed.cues.len(), 2, "{parsed:?}");
        assert_eq!(parsed.cues[0].text, "黄色 逐字");
        assert_eq!(parsed.cues[1].start_secs, 4.5);
        assert_eq!(parsed.cues[1].text, "顶部定位");
    }

    #[test]
    fn parse_skips_broken_cues_and_counts_them() {
        let text = "1\nnot a timing line\ntext\n\n\
                    2\n00:00:05,000 --> 00:00:04,000\nend before start\n\n\
                    3\n00:00:06,000 --> 00:00:07,000\n   \n\n\
                    4\n00:00:08,000 --> 00:00:09,000\nok\n";
        let parsed = parse_srt(text);
        assert_eq!(parsed.cues.len(), 1);
        assert_eq!(parsed.cues[0].text, "ok");
        assert_eq!(parsed.skipped, 3);
    }

    #[test]
    fn srt_vtt_round_trip() {
        let cues = vec![
            SubtitleCue {
                start_secs: 1.25,
                end_secs: 3.5,
                text: "你好\n第二行".into(),
            },
            SubtitleCue {
                start_secs: 3661.001,
                end_secs: 3663.0,
                text: "later".into(),
            },
        ];
        for format in [SubtitleFormat::Srt, SubtitleFormat::WebVtt] {
            let text = serialize(&cues, format);
            let back = parse_subtitles(&text);
            assert_eq!(back.skipped, 0, "{text}");
            assert_eq!(back.cues.len(), 2);
            for (a, b) in cues.iter().zip(&back.cues) {
                assert!((a.start_secs - b.start_secs).abs() < 0.001);
                assert!((a.end_secs - b.end_secs).abs() < 0.001);
                assert_eq!(a.text, b.text);
            }
        }
        assert!(to_srt(&cues).contains("01:01:01,001 --> 01:01:03,000"));
        assert!(to_vtt(&cues).starts_with("WEBVTT\n\n00:00:01.250"));
    }

    #[test]
    fn clean_text_keeps_plain_angle_and_braces() {
        assert_eq!(clean_cue_text("a < b and {x}"), "a < b and {x}");
        assert_eq!(clean_cue_text("<font color=\"#fff\">字</font>"), "字");
        assert_eq!(clean_cue_text("  padded  \n\n"), "padded");
    }
}
