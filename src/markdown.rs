use crate::theme::Palette;
use eframe::egui::{self, Color32, CornerRadius, FontId, RichText, Stroke};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    Heading { level: u8, text: String },
    Paragraph(String),
    BulletItem { indent: usize, marker: String, text: String },
    Blockquote(String),
    CodeBlock { lang: String, code: String },
    Table { headers: Vec<String>, rows: Vec<Vec<String>> },
    Rule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdSpan {
    Text(String),
    Bold(String),
    Code(String),
    Link { label: String, url: String },
}

/// Strips leading YAML frontmatter (`---\n...\n---`) from a Hugging Face README.
pub fn strip_yaml_frontmatter(raw: &str) -> &str {
    let s = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let after_open = if let Some(rest) = s.strip_prefix("---\r\n") {
        rest
    } else if let Some(rest) = s.strip_prefix("---\n") {
        rest
    } else {
        return s;
    };

    let mut offset = 0usize;
    for line in after_open.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]).trim();
        offset += line.len();
        if trimmed == "---" || trimmed == "..." {
            return after_open[offset..].trim_start_matches(&['\r', '\n'][..]);
        }
    }
    s
}

/// Resolves relative Hugging Face links against the repository's `main` branch.
pub fn resolve_hf_url(url: &str, repo_id: &str) -> String {
    let trimmed = url.trim();
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("mailto:")
    {
        return trimmed.to_string();
    }
    if trimmed.starts_with('#') {
        return format!("https://huggingface.co/{repo_id}{trimmed}");
    }
    let clean = trimmed.trim_start_matches("./").trim_start_matches('/');
    format!("https://huggingface.co/{repo_id}/blob/main/{clean}")
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let chars: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() < 3 {
        return false;
    }
    let first = chars[0];
    matches!(first, '-' | '*' | '_') && chars.iter().all(|&c| c == first)
}

fn is_pure_image_or_html_line(trimmed: &str) -> bool {
    if trimmed.starts_with("![") && trimmed.ends_with(')') && trimmed.contains("](") {
        if let Some(close_bracket) = trimmed.find("](") {
            if trimmed[close_bracket + 2..].find(')') == Some(trimmed.len() - close_bracket - 3) {
                return true;
            }
        }
    }
    if trimmed.starts_with("<!--") && trimmed.ends_with("-->") {
        return true;
    }
    if trimmed.starts_with('<') && trimmed.ends_with('>') {
        let low = trimmed.to_ascii_lowercase();
        if low.starts_with("<img")
            || low.starts_with("<p")
            || low.starts_with("</p")
            || low.starts_with("<div")
            || low.starts_with("</div")
            || low.starts_with("<br")
            || low.starts_with("<a ")
            || low.starts_with("</a")
            || low.starts_with("<picture")
            || low.starts_with("</picture")
            || low.starts_with("<source")
            || low.starts_with("<details")
            || low.starts_with("</details")
            || low.starts_with("<summary")
            || low.starts_with("</summary")
        {
            let stripped = strip_simple_html_tags(trimmed);
            return stripped.trim().is_empty();
        }
    }
    false
}

fn strip_simple_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn split_table_row(line: &str) -> Vec<String> {
    let mut s = line.trim();
    if let Some(rest) = s.strip_prefix('|') {
        s = rest;
    }
    if let Some(rest) = s.strip_suffix('|') {
        s = rest;
    }
    s.split('|').map(|c| c.trim().to_string()).collect()
}

fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('|') && !trimmed.contains('-') {
        return false;
    }
    let cells = split_table_row(trimmed);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let t = c.trim();
            !t.is_empty()
                && t.chars().all(|ch| matches!(ch, '-' | ':' | ' '))
                && t.contains('-')
        })
}

fn parse_list_item(line: &str) -> Option<(usize, String, String)> {
    let leading_spaces = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
    let rest = &line[leading_spaces..];
    if let Some(after) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        return Some((leading_spaces / 2, "•".to_string(), after.trim().to_string()));
    }
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && digits <= 3 {
        let after_num = &rest[digits..];
        if let Some(after) = after_num.strip_prefix(". ").or_else(|| after_num.strip_prefix(") ")) {
            let marker = format!("{}.", &rest[..digits]);
            return Some((leading_spaces / 2, marker, after.trim().to_string()));
        }
    }
    None
}

/// Parses a Markdown document (with optional YAML frontmatter) into renderable blocks.
pub fn parse_markdown_blocks(raw: &str) -> Vec<MdBlock> {
    let body = strip_yaml_frontmatter(raw);
    let lines: Vec<&str> = body.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0usize;
    let mut in_html_comment = false;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if in_html_comment {
            if trimmed.contains("-->") {
                in_html_comment = false;
            }
            i += 1;
            continue;
        }
        if trimmed.starts_with("<!--") {
            if !trimmed.contains("-->") {
                in_html_comment = true;
            }
            i += 1;
            continue;
        }

        if trimmed.is_empty() || is_pure_image_or_html_line(trimmed) {
            i += 1;
            continue;
        }

        // Fenced code block
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence = if trimmed.starts_with("```") { "```" } else { "~~~" };
            let lang = trimmed[3..].trim().to_string();
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() && !lines[i].trim().starts_with(fence) {
                code_lines.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            blocks.push(MdBlock::CodeBlock {
                lang,
                code: code_lines.join("\n"),
            });
            continue;
        }

        // ATX Heading
        if trimmed.starts_with('#') {
            let hashes = trimmed.chars().take_while(|&c| c == '#').count();
            if hashes <= 6 && trimmed.as_bytes().get(hashes) == Some(&b' ') {
                let text = trimmed[hashes + 1..].trim().trim_end_matches('#').trim();
                blocks.push(MdBlock::Heading {
                    level: hashes as u8,
                    text: strip_simple_html_tags(text),
                });
                i += 1;
                continue;
            }
        }

        // Horizontal rule
        if is_horizontal_rule(trimmed) {
            blocks.push(MdBlock::Rule);
            i += 1;
            continue;
        }

        // Table (header line + separator line)
        if trimmed.contains('|') && i + 1 < lines.len() && is_table_separator(lines[i + 1]) {
            let headers = split_table_row(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let row_trim = lines[i].trim();
                if row_trim.is_empty() || !row_trim.contains('|') {
                    break;
                }
                let mut row = split_table_row(row_trim);
                if row.len() < headers.len() {
                    row.resize(headers.len(), String::new());
                }
                rows.push(row);
                i += 1;
            }
            blocks.push(MdBlock::Table { headers, rows });
            continue;
        }

        // Blockquote
        if trimmed.starts_with('>') {
            let mut parts = Vec::new();
            while i < lines.len() && lines[i].trim().starts_with('>') {
                let q = lines[i].trim().trim_start_matches('>').trim();
                if !q.is_empty() {
                    parts.push(q);
                }
                i += 1;
            }
            if !parts.is_empty() {
                blocks.push(MdBlock::Blockquote(parts.join(" ")));
            }
            continue;
        }

        // List item (joins indented continuation lines)
        if let Some((indent, marker, mut text)) = parse_list_item(line) {
            i += 1;
            while i < lines.len() {
                let next = lines[i];
                let next_trim = next.trim();
                if next_trim.is_empty()
                    || next_trim.starts_with('#')
                    || next_trim.starts_with("```")
                    || next_trim.starts_with("~~~")
                    || next_trim.starts_with('>')
                    || is_horizontal_rule(next_trim)
                    || parse_list_item(next).is_some()
                    || (next_trim.contains('|')
                        && i + 1 < lines.len()
                        && is_table_separator(lines[i + 1]))
                {
                    break;
                }
                if next.starts_with("  ") || next.starts_with('\t') {
                    text.push(' ');
                    text.push_str(next_trim);
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::BulletItem { indent, marker, text });
            continue;
        }

        // Paragraph: merge soft-wrapped consecutive prose lines
        let mut para = Vec::new();
        while i < lines.len() {
            let cur = lines[i];
            let ct = cur.trim();
            if ct.is_empty()
                || ct.starts_with('#')
                || ct.starts_with("```")
                || ct.starts_with("~~~")
                || ct.starts_with('>')
                || is_horizontal_rule(ct)
                || is_pure_image_or_html_line(ct)
                || parse_list_item(cur).is_some()
                || (ct.contains('|') && i + 1 < lines.len() && is_table_separator(lines[i + 1]))
            {
                break;
            }
            let cleaned = if ct.starts_with('<') && ct.ends_with('>') {
                strip_simple_html_tags(ct)
            } else {
                ct.to_string()
            };
            if !cleaned.trim().is_empty() {
                para.push(cleaned.trim().to_string());
            }
            i += 1;
        }
        if !para.is_empty() {
            blocks.push(MdBlock::Paragraph(para.join(" ")));
        }
    }

    blocks
}

/// Parses inline Markdown spans (`**bold**`, `` `code` ``, `[label](url)`, skipping inline images).
pub fn parse_inline_spans(input: &str) -> Vec<MdSpan> {
    let mut spans = Vec::new();
    let mut text_buf = String::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;

    let flush_text = |buf: &mut String, out: &mut Vec<MdSpan>| {
        if !buf.is_empty() {
            out.push(MdSpan::Text(std::mem::take(buf)));
        }
    };

    while i < bytes.len() {
        // Inline image ![alt](url) -> drop badge/image syntax cleanly
        if bytes[i] == b'!' && bytes.get(i + 1) == Some(&b'[') {
            if let Some((_alt, _url, end_idx)) = try_parse_md_link(input, i + 1) {
                i = end_idx;
                continue;
            }
        }

        // Inline code `...`
        if bytes[i] == b'`' {
            if let Some(rel_end) = input[i + 1..].find('`') {
                let code = &input[i + 1..i + 1 + rel_end];
                if !code.is_empty() {
                    flush_text(&mut text_buf, &mut spans);
                    spans.push(MdSpan::Code(code.to_string()));
                    i = i + 2 + rel_end;
                    continue;
                }
            }
        }

        // Bold **...**
        if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'*') {
            if let Some(rel_end) = input[i + 2..].find("**") {
                let inner = &input[i + 2..i + 2 + rel_end];
                if !inner.is_empty() && !inner.starts_with(' ') {
                    flush_text(&mut text_buf, &mut spans);
                    spans.push(MdSpan::Bold(inner.to_string()));
                    i = i + 4 + rel_end;
                    continue;
                }
            }
        }

        // Markdown link [label](url) or linked badge [![alt](img)](url)
        if bytes[i] == b'[' {
            if let Some((raw_label, url, end_idx)) = try_parse_md_link(input, i) {
                let clean_label = if raw_label.starts_with("![") {
                    try_parse_md_link(raw_label, 1)
                        .map(|(alt, _, _)| alt.to_string())
                        .unwrap_or_else(|| raw_label.to_string())
                } else {
                    raw_label.replace("**", "").replace('`', "")
                };
                if !clean_label.trim().is_empty() && !url.trim().is_empty() {
                    flush_text(&mut text_buf, &mut spans);
                    spans.push(MdSpan::Link {
                        label: clean_label.trim().to_string(),
                        url: url.trim().to_string(),
                    });
                }
                i = end_idx;
                continue;
            }
        }

        let ch = input[i..].chars().next().unwrap();
        text_buf.push(ch);
        i += ch.len_utf8();
    }

    flush_text(&mut text_buf, &mut spans);
    spans
}

/// Parses `[label](url)` starting at `[` (handling nested `[...]` once, e.g. `[![alt](img)](url)`).
fn try_parse_md_link(s: &str, start: usize) -> Option<(&str, &str, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = start;
    let mut close_bracket = None;
    while i < bytes.len() {
        match bytes[i] {
            b'[' => depth += 1,
            b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close_bracket = Some(i);
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let cb = close_bracket?;
    if bytes.get(cb + 1) != Some(&b'(') {
        return None;
    }
    let mut paren_depth = 0usize;
    let mut j = cb + 1;
    let mut close_paren = None;
    while j < bytes.len() {
        match bytes[j] {
            b'(' => paren_depth += 1,
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                if paren_depth == 0 {
                    close_paren = Some(j);
                    break;
                }
            }
            _ => {}
        }
        j += 1;
    }
    let cp = close_paren?;
    let label = &s[start + 1..cb];
    let url = &s[cb + 2..cp];
    Some((label, url, cp + 1))
}

fn render_inline(
    ui: &mut egui::Ui,
    text: &str,
    repo_id: &str,
    base_size: f32,
    base_color: Color32,
    pal: Palette,
) {
    let spans = parse_inline_spans(text);
    let has_links = spans.iter().any(|s| matches!(s, MdSpan::Link { .. }));

    if !has_links {
        let mut job = egui::text::LayoutJob::default();
        for sp in spans {
            match sp {
                MdSpan::Text(t) => {
                    job.append(
                        &t,
                        0.0,
                        egui::TextFormat {
                            font_id: FontId::proportional(base_size),
                            color: base_color,
                            ..Default::default()
                        },
                    );
                }
                MdSpan::Bold(t) => {
                    job.append(
                        &t,
                        0.0,
                        egui::TextFormat {
                            font_id: FontId::proportional(base_size),
                            color: pal.ink,
                            ..Default::default()
                        },
                    );
                }
                MdSpan::Code(t) => {
                    job.append(
                        &format!(" {t} "),
                        0.0,
                        egui::TextFormat {
                            font_id: FontId::monospace((base_size - 0.8).max(10.0)),
                            color: pal.accent_text,
                            background: pal.surface_2,
                            ..Default::default()
                        },
                    );
                }
                MdSpan::Link { .. } => {}
            }
        }
        ui.add(egui::Label::new(job).wrap());
        return;
    }

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.spacing_mut().item_spacing.y = 2.0;
        for sp in spans {
            match sp {
                MdSpan::Text(t) => {
                    for chunk in split_preserving_spaces(&t) {
                        ui.label(RichText::new(chunk).size(base_size).color(base_color));
                    }
                }
                MdSpan::Bold(t) => {
                    for chunk in split_preserving_spaces(&t) {
                        ui.label(RichText::new(chunk).size(base_size).strong().color(pal.ink));
                    }
                }
                MdSpan::Code(t) => {
                    ui.label(
                        RichText::new(t)
                            .monospace()
                            .size((base_size - 0.8).max(10.0))
                            .color(pal.accent_text)
                            .background_color(pal.surface_2),
                    );
                }
                MdSpan::Link { label, url } => {
                    let full_url = resolve_hf_url(&url, repo_id);
                    if ui
                        .link(RichText::new(label).size(base_size).color(pal.info))
                        .on_hover_text(&full_url)
                        .clicked()
                    {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(full_url));
                    }
                }
            }
        }
    });
}

fn split_preserving_spaces(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        out.push(&s[start..i]);
    }
    out
}

/// Renders parsed Hugging Face README Markdown using Strata's Dark/Light palette.
pub fn render_markdown(
    ui: &mut egui::Ui,
    raw_md: &str,
    repo_id: &str,
    id_prefix: &str,
    copied_code_state: &mut Option<(usize, Instant)>,
    pal: Palette,
) {
    let blocks = parse_markdown_blocks(raw_md);
    if blocks.is_empty() {
        ui.label(RichText::new("Model card has no displayable text.").color(pal.ink_muted));
        return;
    }

    let code_fg = Color32::from_rgb(0xE6, 0xE9, 0xEC);
    let code_muted = Color32::from_rgb(0x9A, 0xA4, 0xAE);

    for (idx, block) in blocks.into_iter().enumerate() {
        match block {
            MdBlock::Heading { level, text } => {
                if idx > 0 {
                    ui.add_space(if level <= 2 { 8.0 } else { 5.0 });
                }
                let (size, color) = match level {
                    1 => (15.5, pal.ink),
                    2 => (13.5, pal.accent_text),
                    3 => (12.5, pal.ink),
                    _ => (11.5, pal.ink_soft),
                };
                ui.add(egui::Label::new(RichText::new(text).size(size).strong().color(color)).wrap());
                if level == 1 {
                    ui.separator();
                }
            }
            MdBlock::Paragraph(text) => {
                render_inline(ui, &text, repo_id, 11.8, pal.ink_soft, pal);
                ui.add_space(4.0);
            }
            MdBlock::BulletItem { indent, marker, text } => {
                ui.horizontal_top(|ui| {
                    ui.add_space(6.0 + (indent.min(4) as f32) * 12.0);
                    ui.label(RichText::new(marker).monospace().size(11.0).color(pal.accent));
                    ui.vertical(|ui| {
                        render_inline(ui, &text, repo_id, 11.8, pal.ink_soft, pal);
                    });
                });
            }
            MdBlock::Blockquote(text) => {
                egui::Frame::new()
                    .fill(pal.surface_2)
                    .inner_margin(egui::Margin { left: 10, right: 8, top: 6, bottom: 6 })
                    .corner_radius(CornerRadius::same(6))
                    .stroke(Stroke::new(1.0_f32, pal.line))
                    .show(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(80.0));
                        render_inline(ui, &text, repo_id, 11.5, pal.ink, pal);
                    });
                ui.add_space(4.0);
            }
            MdBlock::CodeBlock { lang, code } => {
                egui::Frame::new()
                    .fill(pal.code_bg)
                    .inner_margin(egui::Margin::symmetric(10, 7))
                    .corner_radius(CornerRadius::same(6))
                    .stroke(Stroke::new(1.0_f32, pal.line_soft))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let tag = if lang.is_empty() { "code" } else { lang.as_str() };
                            ui.label(RichText::new(tag).monospace().size(10.0).color(code_muted));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let copied = copied_code_state
                                    .map(|(i, at)| i == idx && at.elapsed() < Duration::from_secs(2))
                                    .unwrap_or(false);
                                let lbl = if copied { "Copied" } else { "Copy" };
                                if ui
                                    .small_button(
                                        RichText::new(lbl)
                                            .monospace()
                                            .size(10.0)
                                            .color(if copied { pal.accent } else { code_muted }),
                                    )
                                    .clicked()
                                {
                                    ui.ctx().copy_text(code.clone());
                                    *copied_code_state = Some((idx, Instant::now()));
                                }
                            });
                        });
                        egui::ScrollArea::horizontal()
                            .id_salt(format!("{id_prefix}_code_{idx}"))
                            .show(ui, |ui| {
                                ui.label(RichText::new(&code).monospace().size(11.0).color(code_fg));
                            });
                    });
                ui.add_space(4.0);
            }
            MdBlock::Table { headers, rows } => {
                let ncols = headers.len().max(1);
                egui::Frame::new()
                    .fill(pal.surface_2)
                    .inner_margin(egui::Margin::same(6))
                    .corner_radius(CornerRadius::same(6))
                    .stroke(Stroke::new(1.0_f32, pal.line_soft))
                    .show(ui, |ui| {
                        egui::ScrollArea::horizontal()
                            .id_salt(format!("{id_prefix}_tbl_{idx}"))
                            .show(ui, |ui| {
                                egui::Grid::new(format!("{id_prefix}_grid_{idx}"))
                                    .num_columns(ncols)
                                    .striped(true)
                                    .spacing([12.0, 4.0])
                                    .show(ui, |ui| {
                                        for h in &headers {
                                            ui.label(
                                                RichText::new(h.replace("**", "").replace('`', ""))
                                                    .monospace()
                                                    .size(11.0)
                                                    .strong()
                                                    .color(pal.ink),
                                            );
                                        }
                                        ui.end_row();
                                        for row in &rows {
                                            for cell in row.iter().take(ncols) {
                                                render_inline(ui, cell, repo_id, 10.8, pal.ink_soft, pal);
                                            }
                                            ui.end_row();
                                        }
                                    });
                            });
                    });
                ui.add_space(4.0);
            }
            MdBlock::Rule => {
                ui.add_space(2.0);
                ui.separator();
                ui.add_space(2.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_yaml_frontmatter_and_parses_hf_readme_blocks() {
        let sample = r#"---
license: apache-2.0
base_model: Qwen/Qwen4-35B-A3B
tags:
- strata
---

![Banner](assets/banner.png)

> Use the [other pack](https://huggingface.co/org/other) for uncensored weights.

# Qwen4 Strata Pack

First line of a soft-wrapped
paragraph with **bold** and `int8` code.

| Pack | Size |
| --- | ---: |
| Compact | 11.49 GB |
| Balanced | 22.64 GB |

```bash
strata launch --family qwen4-35b-a3b
```

- Item one
- Item two
"#;
        let blocks = parse_markdown_blocks(sample);
        assert!(matches!(&blocks[0], MdBlock::Blockquote(q) if q.contains("[other pack]")));
        assert!(matches!(&blocks[1], MdBlock::Heading { level: 1, text } if text == "Qwen4 Strata Pack"));
        assert!(matches!(&blocks[2], MdBlock::Paragraph(p) if p.contains("soft-wrapped paragraph")));
        assert!(matches!(&blocks[3], MdBlock::Table { headers, rows } if headers.len() == 2 && rows.len() == 2));
        assert!(matches!(&blocks[4], MdBlock::CodeBlock { lang, code } if lang == "bash" && code.contains("strata launch")));
        assert!(matches!(&blocks[5], MdBlock::BulletItem { text, .. } if text == "Item one"));
    }

    #[test]
    fn parses_inline_links_bold_code_and_resolves_relative_hf_urls() {
        let spans = parse_inline_spans(
            "Built from **BF16** via [Strata](https://github.com/Niko1221/Strata) (`v1.2`) and [guide](docs/run.md).",
        );
        assert!(spans.contains(&MdSpan::Bold("BF16".into())));
        assert!(spans.contains(&MdSpan::Code("v1.2".into())));
        assert!(spans.contains(&MdSpan::Link {
            label: "Strata".into(),
            url: "https://github.com/Niko1221/Strata".into(),
        }));
        assert_eq!(
            resolve_hf_url("docs/run.md", "strata-engine/Qwen4-35B-A3B-Strata"),
            "https://huggingface.co/strata-engine/Qwen4-35B-A3B-Strata/blob/main/docs/run.md"
        );
        assert_eq!(
            resolve_hf_url("https://example.com/a", "strata-engine/Qwen4-35B-A3B-Strata"),
            "https://example.com/a"
        );
    }
}
