use std::collections::{
    BTreeSet,
    HashSet,
};

use crate::config::{
    FormatterConfig,
    IndentKind,
    LineEnding,
};
use crate::lexer::{
    Lexer,
    Token,
    TokenVariant,
};
use crate::parser::{
    Declaration,
    Parser,
};
use crate::TokenData;

#[derive(Clone, Copy, Debug)]
struct FormatToken {
    variant: TokenVariant,
    original_start: u32,
    start: usize,
    end: usize,
    line: usize,
}

#[derive(Clone, Copy, Debug)]
struct Delimiter {
    close: TokenVariant,
    core_root: bool,
    base_indent: usize,
}

/// Formats Xenomorph source without removing any existing line breaks.
///
/// Existing line boundaries are hard layout constraints. The formatter only
/// normalizes indentation and adds line breaks where declarations need to be
/// expanded.
pub fn format_xenomorph(source: &str, config: &FormatterConfig) -> String {
    format_source(source, config, None)
}

/// Formats complete source lines using the surrounding document as layout context.
///
/// `range` uses UTF-8 byte offsets and must start and end at line boundaries (or
/// EOF). The returned text replaces only those lines, including their line endings.
pub fn format_xenomorph_range(
    source: &str,
    range: std::ops::Range<usize>,
    config: &FormatterConfig,
) -> String {
    format_source(source, config, Some(range))
}

fn format_source(
    source: &str,
    config: &FormatterConfig,
    range: Option<std::ops::Range<usize>>,
) -> String {
    let tokens = match Lexer::tokenize(source) {
        Ok(tokens) => tokens,
        Err(error) if error.location.text(source).starts_with('#') => {
            return range.map_or_else(|| source.into(), |range| source[range].into());
        }
        Err(_) => {
            let output_ending = output_line_ending(source, config.line_ending);
            let normalized = normalize_line_endings(source);
            let formatted = convert_line_endings(&normalized, output_ending);
            return select_formatted_range(source, &[], &BTreeSet::new(), formatted, range);
        }
    };
    let (ast, _) = Parser::parse(&tokens, source);
    format_with_syntax(source, &tokens, &ast, config, range)
}

/// Formats source using a previously produced token stream and AST.
///
/// This entry point is intended for language servers and other callers that
/// already retain parser results. Custom block contents are restored verbatim after layout.
pub fn format_xenomorph_with_syntax(
    source: &str,
    tokens: &[Token],
    ast: &[Declaration],
    config: &FormatterConfig,
) -> String {
    format_with_syntax(source, tokens, ast, config, None)
}

/// Formats complete source lines using cached syntax for the full document.
/// The range and returned text follow the same contract as `format_xenomorph_range`.
pub fn format_xenomorph_range_with_syntax(
    source: &str,
    tokens: &[Token],
    ast: &[Declaration],
    range: std::ops::Range<usize>,
    config: &FormatterConfig,
) -> String {
    format_with_syntax(source, tokens, ast, config, Some(range))
}

fn format_with_syntax(
    source: &str,
    tokens: &[Token],
    ast: &[Declaration],
    config: &FormatterConfig,
    range: Option<std::ops::Range<usize>>,
) -> String {
    // Range formatting maps lines back to the original text, so it keeps import order.
    if config.sort_imports && range.is_none() {
        if let Some(sorted) = sorted_imports(source, tokens, ast) {
            if let Ok(tokens) = Lexer::tokenize(&sorted) {
                let (ast, _) = Parser::parse(&tokens, &sorted);
                let config = FormatterConfig {
                    sort_imports: false,
                    ..config.clone()
                };
                return format_with_syntax(&sorted, &tokens, &ast, &config, None);
            }
        }
    }
    let original_source = source;
    let output_ending = output_line_ending(source, config.line_ending);
    let fmt_tokens = format_tokens(source, tokens);
    let source = normalize_line_endings(source);
    let max_line_length = config.max_line_length.max(1);
    let indent_width = config.indent_width.max(1);

    let declarations = type_declaration_ranges(&fmt_tokens, ast);
    let roots = core_root_openers(&fmt_tokens, &declarations);
    let mut breaks = annotation_breaks(
        &source,
        &fmt_tokens,
        &declarations,
        max_line_length,
        indent_width,
    );
    breaks.extend(structural_breaks(
        &source,
        &fmt_tokens,
        &declarations,
        &breaks,
        max_line_length,
        indent_width,
    ));
    for declaration in ast {
        if let Declaration::Import {
            location, public, ..
        } = declaration
        {
            let start = fmt_tokens
                .partition_point(|t| t.original_start < (*public).unwrap_or(*location).start);
            let end = fmt_tokens.partition_point(|t| t.original_start < location.end);
            if let Some(open) =
                (start..end).find(|i| fmt_tokens[*i].variant == TokenVariant::LCurly)
            {
                if let Some(close) = matching_delimiter(&fmt_tokens, open, end) {
                    if source_range_exceeds_margin(
                        &source,
                        fmt_tokens[start].start,
                        fmt_tokens[close].end + 1,
                        0,
                        max_line_length,
                        indent_width,
                    ) {
                        add_delimited_list_breaks(&fmt_tokens, open, close, &mut breaks);
                    }
                }
            }
        }
    }
    let trailing_commas = trailing_comma_insertions(&source, &fmt_tokens, &breaks);
    let wrapped = apply_insertions(&source, &breaks, &trailing_commas);
    let remapped_tokens = remap_token_lines(&source, &fmt_tokens, &breaks);
    let formatted = reindent(&wrapped, &remapped_tokens, &roots, config);

    let formatted = convert_line_endings(&formatted, output_ending);
    let formatted = restore_custom_blocks(original_source, tokens, formatted);
    select_formatted_range(original_source, tokens, &breaks, formatted, range)
}

struct ImportSlot {
    start: usize,
    end: usize,
    key: String,
    text: String,
}

/// Sorts the names of each import and every run of imports that only whitespace
/// without a blank line separates. `None` when nothing moves.
fn sorted_imports(source: &str, tokens: &[Token], ast: &[Declaration]) -> Option<String> {
    let mut imports = Vec::new();
    for declaration in ast {
        let Declaration::Import {
            public,
            path,
            names,
            location,
            ..
        } = declaration
        else {
            continue;
        };
        let start = (*public).unwrap_or(*location).start as usize;
        let index = tokens.partition_point(|(_, token)| token.start < location.end);
        let end = match tokens.get(index) {
            Some((TokenVariant::Semicolon, semicolon)) => semicolon.end as usize,
            _ => return None,
        };
        imports.push(ImportSlot {
            start,
            end,
            key: path.join("::").to_lowercase(),
            text: sorted_import_names(source, start, end, names),
        });
    }

    let mut order: Vec<usize> = (0..imports.len()).collect();
    let mut group_start = 0;
    for index in 1..=imports.len() {
        let separated = index == imports.len() || {
            let gap = &source[imports[index - 1].end..imports[index].start];
            !gap.trim().is_empty() || gap.matches('\n').count() > 1
        };
        if separated {
            order[group_start..index].sort_by(|left, right| {
                (&imports[*left].key, left).cmp(&(&imports[*right].key, right))
            });
            group_start = index;
        }
    }

    let mut sorted = String::with_capacity(source.len());
    let mut cursor = 0;
    for (slot, import) in order.iter().map(|index| &imports[*index]).enumerate() {
        sorted.push_str(&source[cursor..imports[slot].start]);
        sorted.push_str(&import.text);
        cursor = imports[slot].end;
    }
    sorted.push_str(&source[cursor..]);
    (sorted != source).then_some(sorted)
}

/// The import text with its selected names sorted. Lists with comments keep their order.
fn sorted_import_names(source: &str, start: usize, end: usize, names: &[TokenData]) -> String {
    let text = &source[start..end];
    let (Some(first), Some(last)) = (names.first(), names.last()) else {
        return text.into();
    };
    let separators: Vec<_> = names
        .windows(2)
        .map(|pair| &source[pair[0].end as usize..pair[1].start as usize])
        .collect();
    let leading = source[start..first.start as usize]
        .rsplit_once('{')
        .is_some_and(|(_, inner)| inner.trim().is_empty());
    let trailing = source[last.end as usize..end]
        .split_once('}')
        .is_some_and(|(inner, _)| matches!(inner.trim(), "" | ","));
    if !leading || !trailing || separators.iter().any(|separator| separator.trim() != ",") {
        return text.into();
    }
    let mut sorted: Vec<_> = names.iter().map(|name| name.text(source)).collect();
    sorted.sort_by_key(|name| (name.to_lowercase(), *name));
    let mut result = source[start..first.start as usize].to_string();
    for (index, name) in sorted.iter().enumerate() {
        if index > 0 {
            result.push_str(separators[index - 1]);
        }
        result.push_str(name);
    }
    result.push_str(&source[last.end as usize..end]);
    result
}

fn select_formatted_range(
    source: &str,
    tokens: &[Token],
    breaks: &BTreeSet<usize>,
    formatted: String,
    range: Option<std::ops::Range<usize>>,
) -> String {
    let Some(range) = range else {
        return formatted;
    };
    if formatted == source {
        return source[range].into();
    }
    let normalized = normalize_line_endings(source);
    let starts = line_starts(&formatted);
    let formatted_offset = |offset: usize| {
        if offset == source.len() {
            return formatted.len();
        }
        let prefix = normalize_line_endings(&source[..offset]);
        let mut line = prefix.bytes().filter(|byte| *byte == b'\n').count();
        // Custom block contents are restored verbatim, including lone CRs.
        for (_, token) in tokens.iter().filter(|(kind, token)| {
            *kind == TokenVariant::CustomBlock && (token.start as usize) < offset
        }) {
            let text = &source[token.start as usize..(token.end as usize).min(offset)];
            line -= normalize_line_endings(text)
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                - text.bytes().filter(|byte| *byte == b'\n').count();
        }
        // Existing line breaks survive layout. Count only newly inserted breaks
        // before this original boundary to find its line in the formatted text.
        line += breaks
            .range(..prefix.len())
            .filter(|offset| {
                !normalized[..**offset].ends_with('\n') && !normalized[**offset..].starts_with('\n')
            })
            .count();
        starts.get(line).copied().unwrap_or(formatted.len())
    };
    formatted[formatted_offset(range.start)..formatted_offset(range.end)].into()
}

fn restore_custom_blocks(source: &str, tokens: &[Token], formatted: String) -> String {
    let originals: Vec<_> = tokens
        .iter()
        .filter(|(kind, _)| *kind == TokenVariant::CustomBlock)
        .map(|(_, token)| token.text(source))
        .collect();
    if originals.is_empty() {
        return formatted;
    }
    let Ok(tokens) = Lexer::tokenize(&formatted) else {
        return source.into();
    };
    let blocks: Vec<_> = tokens
        .iter()
        .filter(|(kind, _)| *kind == TokenVariant::CustomBlock)
        .collect();
    if blocks.len() != originals.len() {
        return source.into();
    }
    let mut restored = String::new();
    let mut start = 0;
    for ((_, range), original) in blocks.into_iter().zip(originals) {
        restored.push_str(&formatted[start..range.start as usize]);
        restored.push_str(original);
        start = range.end as usize;
    }
    restored.push_str(&formatted[start..]);
    restored
}

fn normalize_line_endings(source: &str) -> String {
    source.replace("\r\n", "\n").replace('\r', "\n")
}

fn output_line_ending(source: &str, configured: LineEnding) -> &'static str {
    match configured {
        LineEnding::Lf => "\n",
        LineEnding::Crlf => "\r\n",
        LineEnding::Auto if source.contains("\r\n") || source.contains('\r') => "\r\n",
        LineEnding::Auto => "\n",
    }
}

fn convert_line_endings(source: &str, line_ending: &str) -> String {
    if line_ending == "\n" {
        source.to_string()
    } else {
        source.replace('\n', line_ending)
    }
}

fn format_tokens(source: &str, tokens: &[Token]) -> Vec<FormatToken> {
    let normalized = normalize_line_endings(source);
    let starts = line_starts(&normalized);
    let removed: Vec<_> = source
        .match_indices("\r\n")
        .map(|(offset, _)| offset)
        .collect();
    let normalize_offset =
        |offset: u32| offset as usize - removed.partition_point(|r| *r < offset as usize);
    tokens
        .iter()
        .map(|(variant, data)| {
            let start = normalize_offset(data.start);
            let line = starts
                .partition_point(|offset| *offset <= start)
                .saturating_sub(1);
            FormatToken {
                variant: *variant,
                original_start: data.start,
                start,
                end: normalize_offset(data.end),
                line,
            }
        })
        .collect()
}

fn line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(
        source
            .match_indices('\n')
            .map(|(index, _)| index.saturating_add(1)),
    );
    starts
}

fn structural_breaks(
    source: &str,
    tokens: &[FormatToken],
    declarations: &[(usize, usize)],
    annotation_breaks: &BTreeSet<usize>,
    max_line_length: usize,
    indent_width: usize,
) -> BTreeSet<usize> {
    let mut breaks = BTreeSet::new();

    for &(index, end) in declarations {
        let Some(eq) =
            (index..end).find(|candidate| tokens[*candidate].variant == TokenVariant::Eq)
        else {
            continue;
        };
        let core_start = eq + 1;
        if core_start >= end {
            continue;
        }

        let annotation_indices = top_level_annotations(tokens, core_start, end);
        let core_end = annotation_indices.first().copied().unwrap_or(end);
        let core_variant = tokens[core_start].variant;

        if matches!(core_variant, TokenVariant::Or | TokenVariant::And) {
            for operator in (core_start..core_end).filter(|candidate| {
                tokens[*candidate].variant == core_variant
                    && delimiter_depth(tokens, core_start, *candidate) == 0
            }) {
                insert_before_if_same_line(tokens, operator, &mut breaks);
            }
            continue;
        }

        let core_last = core_end.saturating_sub(1);
        let core_suffix_end = if annotation_indices.is_empty() {
            tokens[end].end
        } else {
            tokens[core_last].end
        };
        if !source_range_exceeds_margin(
            source,
            tokens[index].start,
            core_suffix_end,
            0,
            max_line_length,
            indent_width,
        ) {
            wrap_declaration_generics_if_needed(
                source,
                tokens,
                index,
                eq,
                max_line_length,
                indent_width,
                &mut breaks,
            );
            continue;
        }

        let mut wrapped = false;
        if let Some(root_open) = core_collection_opener(tokens, core_start, core_end) {
            if let Some(root_close) = matching_delimiter(tokens, root_open, core_end) {
                if root_close > root_open + 1 {
                    add_delimited_list_breaks(tokens, root_open, root_close, &mut breaks);
                    wrapped = true;
                }
            }
        }

        if !wrapped {
            if tokens[eq].line == tokens[core_start].line {
                breaks.insert(tokens[core_start].start);
            }

            if source_range_exceeds_margin(
                source,
                tokens[core_start].start,
                core_suffix_end,
                indent_width,
                max_line_length,
                indent_width,
            ) {
                if let Some(generic_open) = (core_start..core_end)
                    .find(|candidate| tokens[*candidate].variant == TokenVariant::Lt)
                {
                    if let Some(generic_close) = matching_delimiter(tokens, generic_open, core_end)
                    {
                        add_delimited_list_breaks(tokens, generic_open, generic_close, &mut breaks);
                    }
                }
            }
        }

        wrap_declaration_generics_if_needed(
            source,
            tokens,
            index,
            eq,
            max_line_length,
            indent_width,
            &mut breaks,
        );

        breaks.extend(annotation_breaks.iter().copied());
    }

    breaks
}

fn wrap_declaration_generics_if_needed(
    source: &str,
    tokens: &[FormatToken],
    declaration_start: usize,
    eq: usize,
    max_line_length: usize,
    indent_width: usize,
    breaks: &mut BTreeSet<usize>,
) {
    if !source_range_exceeds_margin(
        source,
        tokens[declaration_start].start,
        tokens[eq].end,
        0,
        max_line_length,
        indent_width,
    ) {
        return;
    }

    let Some(generic_open) =
        (declaration_start..eq).find(|candidate| tokens[*candidate].variant == TokenVariant::Lt)
    else {
        return;
    };
    if let Some(generic_close) = matching_delimiter(tokens, generic_open, eq) {
        add_delimited_list_breaks(tokens, generic_open, generic_close, breaks);
    }
}

fn annotation_breaks(
    source: &str,
    tokens: &[FormatToken],
    declarations: &[(usize, usize)],
    max_line_length: usize,
    indent_width: usize,
) -> BTreeSet<usize> {
    let starts = line_starts(source);
    let lines = source.split('\n').collect::<Vec<_>>();
    let mut breaks = BTreeSet::new();

    for &(declaration_start, end) in declarations {
        let Some(eq) = (declaration_start..end)
            .find(|candidate| tokens[*candidate].variant == TokenVariant::Eq)
        else {
            continue;
        };
        let core_start = eq + 1;
        let annotations = top_level_annotations(tokens, core_start, end);
        if annotations.is_empty() {
            continue;
        }

        let force_annotation_line = matches!(
            tokens.get(core_start).map(|token| token.variant),
            Some(TokenVariant::Or | TokenVariant::And)
        );
        let annotation_ranges = annotations
            .iter()
            .enumerate()
            .map(|(position, start)| {
                let boundary = annotations.get(position + 1).copied().unwrap_or(end);
                let last_token = boundary.saturating_sub(1).max(*start);
                (*start, last_token)
            })
            .collect::<Vec<_>>();

        let mut previous_end = annotations[0].saturating_sub(1);
        let mut current_length = visual_prefix_length(
            source,
            &starts,
            tokens[annotations[0]].line,
            tokens[annotations[0]].start,
            indent_width,
        );

        for (position, (annotation_start, annotation_end)) in
            annotation_ranges.iter().copied().enumerate()
        {
            let start_token = tokens[annotation_start];
            let end_token = tokens[annotation_end];
            let follows_on_same_line = tokens[previous_end].line == start_token.line;
            if !follows_on_same_line {
                current_length = visual_prefix_length(
                    source,
                    &starts,
                    start_token.line,
                    start_token.start,
                    indent_width,
                );
            }

            let gap_length = if follows_on_same_line {
                visual_length(
                    &source[tokens[previous_end].end..start_token.start],
                    indent_width,
                )
            } else {
                0
            };
            let annotation_text = &source[start_token.start..end_token.end];
            let first_line_length = visual_length(
                annotation_text.split('\n').next().unwrap_or_default(),
                indent_width,
            );
            let suffix_length =
                if position + 1 == annotation_ranges.len() && end_token.line == tokens[end].line {
                    visual_length(&source[end_token.end..tokens[end].end], indent_width)
                } else {
                    0
                };
            let projected_length = current_length
                .saturating_add(gap_length)
                .saturating_add(first_line_length)
                .saturating_add(suffix_length);
            let line_is_overlong = lines
                .get(start_token.line)
                .is_some_and(|line| visual_length(line, indent_width) > max_line_length);
            let starts_after_content = follows_on_same_line
                && !source[line_start(&starts, start_token.line)..start_token.start]
                    .trim()
                    .is_empty();
            let start_new_line = starts_after_content
                && ((position == 0 && (force_annotation_line || line_is_overlong))
                    || projected_length > max_line_length);

            if start_new_line {
                breaks.insert(start_token.start);
                current_length = indent_width.saturating_add(first_line_length);
            } else {
                current_length = current_length
                    .saturating_add(gap_length)
                    .saturating_add(first_line_length);
            }

            if annotation_text.contains('\n') {
                current_length = visual_length(
                    annotation_text.rsplit('\n').next().unwrap_or_default(),
                    indent_width,
                );
            }
            previous_end = annotation_end;
        }
    }

    breaks
}

fn type_declaration_ranges(tokens: &[FormatToken], ast: &[Declaration]) -> Vec<(usize, usize)> {
    ast.iter()
        .filter_map(|declaration| {
            let Declaration::Type {
                from, to, public, ..
            } = declaration
            else {
                return None;
            };
            let start = tokens
                .binary_search_by_key(&(*public).unwrap_or(*from).start, |token| {
                    token.original_start
                })
                .ok()?;
            let last_syntax_token = tokens
                .binary_search_by_key(&to.start, |token| token.original_start)
                .ok()?;
            let end = (last_syntax_token..tokens.len())
                .find(|candidate| tokens[*candidate].variant == TokenVariant::Semicolon)?;
            Some((start, end))
        })
        .collect()
}

fn top_level_annotations(tokens: &[FormatToken], start: usize, end: usize) -> Vec<usize> {
    let mut stack = Vec::new();
    let mut annotations = Vec::new();

    for (index, token) in tokens.iter().enumerate().take(end).skip(start) {
        if token.variant == TokenVariant::At && stack.is_empty() {
            annotations.push(index);
        }
        update_delimiter_stack(&mut stack, token.variant, false, 0);
    }

    annotations
}

fn core_collection_opener(
    tokens: &[FormatToken],
    core_start: usize,
    core_end: usize,
) -> Option<usize> {
    match tokens.get(core_start)?.variant {
        TokenVariant::LCurly | TokenVariant::LBracket => Some(core_start),
        TokenVariant::Enum => (core_start + 1..core_end)
            .find(|candidate| tokens[*candidate].variant == TokenVariant::LCurly),
        _ => None,
    }
}

fn core_root_openers(tokens: &[FormatToken], declarations: &[(usize, usize)]) -> HashSet<usize> {
    let mut roots = HashSet::new();

    for &(index, end) in declarations {
        if let Some(eq) =
            (index..end).find(|candidate| tokens[*candidate].variant == TokenVariant::Eq)
        {
            let core_start = eq + 1;
            let annotations = top_level_annotations(tokens, core_start, end);
            let core_end = annotations.first().copied().unwrap_or(end);
            if let Some(root) = core_collection_opener(tokens, core_start, core_end) {
                roots.insert(tokens[root].start);
            }
        }
    }

    roots
}

fn matching_delimiter(tokens: &[FormatToken], open: usize, end: usize) -> Option<usize> {
    let expected = closing_variant(tokens.get(open)?.variant)?;
    let mut stack = Vec::new();

    for (index, token) in tokens.iter().enumerate().take(end).skip(open) {
        if let Some(close) = closing_variant(token.variant) {
            stack.push(close);
        } else if is_closing(token.variant) {
            if stack.pop() != Some(token.variant) {
                return None;
            }
            if stack.is_empty() && token.variant == expected {
                return Some(index);
            }
        }
    }

    None
}

fn delimiter_depth(tokens: &[FormatToken], start: usize, end: usize) -> usize {
    let mut stack = Vec::new();
    for token in tokens.iter().take(end).skip(start) {
        update_delimiter_stack(&mut stack, token.variant, false, 0);
    }
    stack.len()
}

fn add_delimited_list_breaks(
    tokens: &[FormatToken],
    open: usize,
    close: usize,
    breaks: &mut BTreeSet<usize>,
) {
    if tokens[open].line == tokens[open + 1].line {
        breaks.insert(tokens[open].end);
    }

    let mut stack = Vec::new();
    for index in open..close {
        let token = tokens[index];
        if token.variant == TokenVariant::Comma
            && stack.len() == 1
            && tokens
                .get(index + 1)
                .is_some_and(|next| next.line == token.line)
        {
            breaks.insert(token.end);
        }
        update_delimiter_stack(&mut stack, token.variant, false, 0);
    }

    let previous = tokens[close - 1];
    if previous.variant != TokenVariant::Comma && previous.line == tokens[close].line {
        breaks.insert(tokens[close].start);
    }
}

fn insert_before_if_same_line(tokens: &[FormatToken], index: usize, breaks: &mut BTreeSet<usize>) {
    if index > 0 && tokens[index - 1].line == tokens[index].line {
        breaks.insert(tokens[index].start);
    }
}

fn source_range_exceeds_margin(
    source: &str,
    start: usize,
    end: usize,
    first_line_prefix: usize,
    max_line_length: usize,
    indent_width: usize,
) -> bool {
    source[start..end]
        .split('\n')
        .enumerate()
        .any(|(line, content)| {
            visual_length(content, indent_width) + if line == 0 { first_line_prefix } else { 0 }
                > max_line_length
        })
}

fn trailing_comma_insertions(
    source: &str,
    tokens: &[FormatToken],
    breaks: &BTreeSet<usize>,
) -> BTreeSet<usize> {
    let mut commas = BTreeSet::new();

    for (open, token) in tokens.iter().enumerate() {
        if closing_variant(token.variant).is_none() {
            continue;
        }
        let Some(close) = matching_delimiter(tokens, open, tokens.len()) else {
            continue;
        };
        if close <= open + 1 || tokens[close - 1].variant == TokenVariant::Comma {
            continue;
        }

        let is_multiline = tokens[open].line != tokens[close].line
            || breaks
                .range(tokens[open].end..=tokens[close].start)
                .next()
                .is_some();
        if is_multiline && !source[tokens[close - 1].end..tokens[close].start].contains(',') {
            commas.insert(tokens[close - 1].end);
        }
    }

    commas
}

fn apply_insertions(source: &str, breaks: &BTreeSet<usize>, commas: &BTreeSet<usize>) -> String {
    if breaks.is_empty() && commas.is_empty() {
        return source.to_string();
    }

    let offsets = breaks.union(commas).copied().collect::<BTreeSet<_>>();
    let mut output = String::with_capacity(source.len() + breaks.len() + commas.len());
    let mut previous = 0;
    for offset in offsets {
        if offset > source.len() || offset < previous {
            continue;
        }
        output.push_str(&source[previous..offset]);
        if commas.contains(&offset) {
            output.push(',');
        }
        if breaks.contains(&offset)
            && !output.ends_with('\n')
            && !source[offset..].starts_with('\n')
        {
            output.push('\n');
        }
        previous = offset;
    }
    output.push_str(&source[previous..]);
    output
}

fn remap_token_lines(
    source: &str,
    tokens: &[FormatToken],
    breaks: &BTreeSet<usize>,
) -> Vec<FormatToken> {
    tokens
        .iter()
        .map(|token| FormatToken {
            line: token.line
                + breaks
                    .iter()
                    .filter(|offset| {
                        **offset <= token.start
                            && !source[..**offset].ends_with('\n')
                            && !source[**offset..].starts_with('\n')
                    })
                    .count(),
            ..*token
        })
        .collect()
}

fn reindent(
    source: &str,
    tokens: &[FormatToken],
    roots: &HashSet<usize>,
    config: &FormatterConfig,
) -> String {
    let indent_unit = match config.indent_kind {
        IndentKind::Space => " ".repeat(config.indent_width.max(1)),
        IndentKind::Tab => "\t".to_string(),
    };
    let lines = source.split('\n').collect::<Vec<_>>();
    let in_block_comment = lines_starting_in_block_comment(source);
    let mut output = String::with_capacity(source.len());
    let mut stack: Vec<Delimiter> = Vec::new();
    let mut token_index = 0;
    let mut in_type_declaration = false;
    let mut after_equals = false;

    for (line_index, line) in lines.iter().enumerate() {
        let first_token = token_index;
        while token_index < tokens.len() && tokens[token_index].line == line_index {
            token_index += 1;
        }
        let line_tokens = &tokens[first_token..token_index];

        let mut indent_level = stack
            .last()
            .map_or(0, |delimiter| delimiter.base_indent + 1);
        let mut leading_depth = stack.len();
        let mut closes_core_root = false;
        for token in line_tokens {
            let Some(last) = leading_depth
                .checked_sub(1)
                .and_then(|index| stack.get(index))
            else {
                break;
            };
            if token.variant != last.close {
                break;
            }
            closes_core_root |= last.core_root;
            indent_level = last.base_indent;
            leading_depth -= 1;
        }

        let starts_type = line_tokens
            .iter()
            .any(|token| token.variant == TokenVariant::Type);
        let starts_semicolon = line_tokens
            .first()
            .is_some_and(|token| token.variant == TokenVariant::Semicolon);
        let continuation = in_type_declaration
            && after_equals
            && leading_depth == 0
            && !closes_core_root
            && !starts_type
            && !starts_semicolon;
        indent_level = indent_level.max(usize::from(continuation));
        let trimmed = line.trim();

        if in_block_comment[line_index] && !trimmed.is_empty() {
            // Keep conventional ` * ` alignment under the comment opener.
            output.push_str(&indent_unit.repeat(indent_level));
            if trimmed.starts_with('*') {
                output.push(' ');
            }
            output.push_str(trimmed);
        } else if !trimmed.is_empty() {
            output.push_str(&indent_unit.repeat(indent_level));
            output.push_str(&normalize_operator_prefix(trimmed));
        }
        if line_index + 1 < lines.len() {
            output.push('\n');
        }

        for token in line_tokens {
            if token.variant == TokenVariant::Type && stack.is_empty() {
                in_type_declaration = true;
                after_equals = false;
            }
            if token.variant == TokenVariant::Eq && in_type_declaration && stack.is_empty() {
                after_equals = true;
            }
            let delimiter_indent = stack
                .last()
                .map_or(indent_level, |delimiter| delimiter.base_indent + 1);
            update_delimiter_stack(
                &mut stack,
                token.variant,
                roots.contains(&token.start),
                delimiter_indent,
            );
            if token.variant == TokenVariant::Semicolon && stack.is_empty() {
                in_type_declaration = false;
                after_equals = false;
            }
        }
    }

    output
}

/// For each line, whether it starts inside a `/* */` or `/** */` comment.
fn lines_starting_in_block_comment(source: &str) -> Vec<bool> {
    let mut result = vec![false];
    let mut chars = source.chars().peekable();
    let (mut in_block, mut in_string, mut in_line_comment) = (false, false, false);
    while let Some(c) = chars.next() {
        if c == '\n' {
            in_line_comment = false;
            result.push(in_block);
            continue;
        }
        if in_line_comment {
            continue;
        }
        if in_block {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_block = false;
            }
        } else if in_string {
            match c {
                '\\' => {
                    chars.next_if(|next| *next != '\n');
                }
                '"' => in_string = false,
                _ => {}
            }
        } else if c == '"' {
            in_string = true;
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            in_block = true;
        } else if c == '/' && chars.peek() == Some(&'/') {
            in_line_comment = true;
        }
    }
    result
}

fn normalize_operator_prefix(line: &str) -> String {
    let mut characters = line.chars();
    let Some(operator @ ('|' | '&')) = characters.next() else {
        return line.to_string();
    };
    let remainder = characters.as_str().trim_start();
    if remainder.is_empty() {
        operator.to_string()
    } else {
        format!("{operator} {remainder}")
    }
}

fn update_delimiter_stack(
    stack: &mut Vec<Delimiter>,
    variant: TokenVariant,
    core_root: bool,
    base_indent: usize,
) {
    if let Some(close) = closing_variant(variant) {
        stack.push(Delimiter {
            close,
            core_root,
            base_indent,
        });
    } else if is_closing(variant)
        && stack
            .last()
            .is_some_and(|delimiter| delimiter.close == variant)
    {
        stack.pop();
    }
}

fn closing_variant(variant: TokenVariant) -> Option<TokenVariant> {
    match variant {
        TokenVariant::LParen => Some(TokenVariant::RParen),
        TokenVariant::LCurly => Some(TokenVariant::RCurly),
        TokenVariant::LBracket => Some(TokenVariant::RBracket),
        TokenVariant::Lt => Some(TokenVariant::Gt),
        _ => None,
    }
}

fn is_closing(variant: TokenVariant) -> bool {
    matches!(
        variant,
        TokenVariant::RParen | TokenVariant::RCurly | TokenVariant::RBracket | TokenVariant::Gt
    )
}

fn line_start(starts: &[usize], line: usize) -> usize {
    starts.get(line).copied().unwrap_or_default()
}

fn visual_prefix_length(
    source: &str,
    starts: &[usize],
    line: usize,
    end: usize,
    indent_width: usize,
) -> usize {
    visual_length(&source[line_start(starts, line)..end], indent_width)
}

fn visual_length(text: &str, indent_width: usize) -> usize {
    let tab_width = indent_width.max(1);
    text.chars().fold(0, |column, character| {
        if character == '\t' {
            column + tab_width - (column % tab_width)
        } else {
            column + 1
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn formatter(max_line_length: usize) -> FormatterConfig {
        FormatterConfig {
            max_line_length,
            ..FormatterConfig::default()
        }
    }

    #[test]
    fn range_formatting_keeps_nested_indentation_and_accounts_for_wrapping_before_selection() {
        let source = "type Before = | string | number;\ntype Selected = {\nnested: {\nvalue: string,\n},\n};\ntype After = | string | number;";
        let start = source.find("value:").unwrap();
        let end = start + "value: string,\n".len();
        let config = formatter(80);
        let expected = "        value: string,\n";
        assert_eq!(
            format_xenomorph_range(source, start..end, &config),
            expected
        );

        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, _) = Parser::parse(&tokens, source);
        assert_eq!(
            format_xenomorph_range_with_syntax(source, &tokens, &ast, start..end, &config),
            expected
        );
    }

    #[test]
    fn range_formatting_includes_inserted_lines_and_configured_line_endings() {
        let source = "type Before = | string | number;\r\ntype Choice = | string | number;\r\ntype After = string;";
        let start = source.find("type Choice").unwrap();
        let end = source.find("type After").unwrap();
        let config = FormatterConfig {
            indent_kind: IndentKind::Tab,
            line_ending: LineEnding::Crlf,
            ..formatter(80)
        };
        assert_eq!(
            format_xenomorph_range(source, start..end, &config),
            "type Choice =\r\n\t| string\r\n\t| number;\r\n"
        );
        assert_eq!(
            format_xenomorph_range(source, end..source.len(), &config),
            "type After = string;"
        );
    }

    #[test]
    fn range_formatting_preserves_opaque_blocks_and_maps_lines_after_them() {
        let source = "##typescript\r\n  raw\ron one line\r\n##;\r\n  type Tail = string;";
        assert!(Lexer::tokenize(source).is_ok());
        let start = source.find("  raw").unwrap();
        let end = source.find("##;").unwrap();
        assert_eq!(
            format_xenomorph_range(source, start..end, &formatter(80)),
            &source[start..end]
        );
        let start = source.find("  type Tail").unwrap();
        assert_eq!(
            format_xenomorph_range(source, start..source.len(), &formatter(80)),
            "type Tail = string;"
        );
    }

    #[test]
    fn range_formatting_handles_lexer_errors_without_returning_the_whole_document() {
        let source =
            "type Before = string;\r\n  type Broken = \"unterminated\r\n  type Tail = string;";
        let start = source.find("  type Broken").unwrap();
        let end = source.find("  type Tail").unwrap();
        assert_eq!(
            format_xenomorph_range(source, start..end, &formatter(80)),
            "  type Broken = \"unterminated\n"
        );
    }

    #[test]
    fn formats_wildcard_imports_without_changing_the_selection() {
        let source = "  import models::*;\n   pub import folder::models::*;";
        let expected = "pub import folder::models::*;\nimport models::*;";
        assert_eq!(format_xenomorph(source, &formatter(80)), expected);
        assert_eq!(format_xenomorph(expected, &formatter(80)), expected);
    }

    #[test]
    fn sorts_imports_and_their_names_within_blank_line_groups() {
        let source = concat!(
            "import zeta::{Gamma, alpha, Beta};\n",
            "pub import alpha::models::{\n    Second,\n    First,\n};\n",
            "\n",
            "import delta::*;\n",
            "// keep\n",
            "import beta::B;\n",
            "import alpha::A;\n",
            "type T = string;\n",
        );
        let expected = concat!(
            "pub import alpha::models::{\n    First,\n    Second,\n};\n",
            "import zeta::{alpha, Beta, Gamma};\n",
            "\n",
            "import delta::*;\n",
            "// keep\n",
            "import alpha::A;\n",
            "import beta::B;\n",
            "type T = string;\n",
        );
        assert_eq!(format_xenomorph(source, &formatter(80)), expected);
        assert_eq!(format_xenomorph(expected, &formatter(80)), expected);

        let tokens = Lexer::tokenize(source).unwrap();
        let (ast, _) = Parser::parse(&tokens, source);
        assert_eq!(
            format_xenomorph_with_syntax(source, &tokens, &ast, &formatter(80)),
            expected
        );

        let config = FormatterConfig {
            sort_imports: false,
            ..formatter(80)
        };
        assert_eq!(format_xenomorph(source, &config), source);
    }

    #[test]
    fn import_lists_with_comments_keep_their_order() {
        let source = "import models::{\n    // reason\n    B,\n    A,\n};";
        assert_eq!(format_xenomorph(source, &formatter(80)), source);
    }

    #[test]
    fn wraps_public_import_lists_and_preserves_comments_and_line_endings() {
        let config = FormatterConfig {
            line_ending: LineEnding::Auto,
            ..formatter(40)
        };
        let source = "pub import folder::models::{ConcreteDeclaration1, ConcreteDeclaration2};";
        let expected = "pub import folder::models::{\n    ConcreteDeclaration1,\n    ConcreteDeclaration2,\n};";
        assert_eq!(format_xenomorph(source, &config), expected);
        assert_eq!(format_xenomorph(expected, &config), expected);
        assert_eq!(
            format_xenomorph("pub import folder::models::{A};", &formatter(30)),
            "pub import folder::models::{\n    A,\n};"
        );
        let source = "import folder::models::{\r\n// reason\r\nConcreteDeclaration1,\r\nConcreteDeclaration2\r\n};";
        let output = format_xenomorph(source, &config);
        assert!(output.contains("\r\n    // reason\r\n"));
        assert!(output.contains("ConcreteDeclaration2,\r\n};"));
        assert_eq!(format_xenomorph(&output, &config), output);
    }

    #[test]
    fn keeps_star_alignment_in_multi_line_comments() {
        let source = "/*\n * Header.\n */\n\n/**\n * Doc.\n */\ntype S = {\n/**\n* Field doc.\n   */\na: string,\n};";
        let expected = "/*\n * Header.\n */\n\n/**\n * Doc.\n */\ntype S = {\n    /**\n     * Field doc.\n     */\n    a: string,\n};";
        assert_eq!(format_xenomorph(source, &formatter(80)), expected);
        assert_eq!(format_xenomorph(expected, &formatter(80)), expected);
    }

    #[test]
    fn puts_every_sum_member_and_its_annotations_on_continuation_lines() {
        let source = "type UNameT1 = string @match(/^[a-zA-Z0-9_]{0,20}$/);\ntype UNameT2 = string @match(/^_[a-zA-Z0-9$]{0,19}$/);\ntype UName =| UNameT1| UNameT2 @maxlen(20);";
        let expected = "type UNameT1 = string @match(/^[a-zA-Z0-9_]{0,20}$/);\ntype UNameT2 = string @match(/^_[a-zA-Z0-9$]{0,19}$/);\ntype UName =\n    | UNameT1\n    | UNameT2\n    @maxlen(20);";

        assert_eq!(format_xenomorph(source, &formatter(100)), expected);
    }

    #[test]
    fn cached_syntax_entry_point_matches_the_standalone_formatter() {
        let source = "type Choice = | First | Second @maxlen(20);";
        let tokens = Lexer::tokenize(source).expect("fixture should tokenize");
        let (ast, diagnostics) = Parser::parse(&tokens, source);
        assert!(diagnostics.is_empty(), "fixture should parse cleanly");

        assert_eq!(
            format_xenomorph_with_syntax(source, &tokens, &ast, &formatter(100)),
            format_xenomorph(source, &formatter(100))
        );
    }

    #[test]
    fn puts_every_intersection_member_on_its_own_line() {
        let source = "type Admin = & User<string> & Audited & Enabled;";
        let expected = "type Admin =\n    & User<string>\n    & Audited\n    & Enabled;";

        assert_eq!(format_xenomorph(source, &formatter(100)), expected);
    }

    #[test]
    fn wraps_struct_tuple_and_enum_members_when_they_exceed_the_margin() {
        let source = "type Person = { firstName: string, lastName: string, age: u8 };\ntype Pair = [VeryLongFirstType, VeryLongSecondType];\ntype Role = enum { Administrator: i8, StandardUser: i8 };";
        let expected = "type Person = {\n    firstName: string,\n    lastName: string,\n    age: u8,\n};\ntype Pair = [\n    VeryLongFirstType,\n    VeryLongSecondType,\n];\ntype Role = enum {\n    Administrator: i8,\n    StandardUser: i8,\n};";

        assert_eq!(format_xenomorph(source, &formatter(40)), expected);
    }

    #[test]
    fn keeps_generics_inline_when_annotations_are_the_only_overlong_component() {
        let source = "type Gt0<T: Numeric> = T @min(1);\ntype BigInt<T: Numeric> = Gt0<T>[] @minlen(1) @Lombok(Getter);";
        let expected = "type Gt0<T: Numeric> = T\n    @min(1);\ntype BigInt<T: Numeric> =\n    Gt0<T>[]\n    @minlen(1)\n    @Lombok(Getter);";

        assert_eq!(format_xenomorph(source, &formatter(30)), expected);
    }

    #[test]
    fn wraps_generics_last_with_indentation_and_trailing_commas() {
        let source = "type ExtremelyLongDeclarationName<FirstType: Numeric, SecondType: Numeric> = ExtremelyLongContainer<FirstType, SecondType>;";
        let expected = "type ExtremelyLongDeclarationName<\n    FirstType: Numeric,\n    SecondType: Numeric,\n> =\n    ExtremelyLongContainer<\n        FirstType,\n        SecondType,\n    >;";

        assert_eq!(format_xenomorph(source, &formatter(30)), expected);
    }

    #[test]
    fn keeps_annotation_parameters_together_and_wraps_annotation_groups() {
        let source = "type Name = string @match(/^[A-Z][a-z]+$/) @minlen(2) @maxlen(40);";
        let expected =
            "type Name = string\n    @match(/^[A-Z][a-z]+$/)\n    @minlen(2) @maxlen(40);";

        assert_eq!(format_xenomorph(source, &formatter(35)), expected);
    }

    #[test]
    fn preserves_all_existing_line_breaks_and_annotation_separation() {
        let source = "type Name = string\n\n    @minlen(2)\n    @maxlen(40);\n";
        let formatted = format_xenomorph(source, &formatter(100));

        assert_eq!(formatted, source);
        assert_eq!(
            formatted.matches('\n').count(),
            source.matches('\n').count()
        );
    }

    #[test]
    fn supports_tab_indentation_and_crlf_output() {
        let config = FormatterConfig {
            indent_kind: IndentKind::Tab,
            indent_width: 4,
            max_line_length: 80,
            line_ending: LineEnding::Crlf,
            sort_imports: true,
        };

        assert_eq!(
            format_xenomorph("type Choice = | A | B;", &config),
            "type Choice =\r\n\t| A\r\n\t| B;"
        );
    }

    #[test]
    fn auto_line_endings_preserve_crlf() {
        let config = FormatterConfig {
            line_ending: LineEnding::Auto,
            ..formatter(80)
        };

        assert_eq!(
            format_xenomorph("type Choice = | A | B;\r\n", &config),
            "type Choice =\r\n    | A\r\n    | B;\r\n"
        );
    }

    #[test]
    fn custom_block_contents_are_preserved_verbatim() {
        let source =
            "##sql\r\n  SELECT  *  \r\n\tFROM table   \r\n  |raw # code\r\n##;\r\n    type A = string;";
        let config = FormatterConfig {
            line_ending: LineEnding::Lf,
            ..Default::default()
        };
        let formatted = format_xenomorph(source, &config);
        let original_tokens = Lexer::tokenize(source).unwrap();
        let formatted_tokens = Lexer::tokenize(&formatted).unwrap();
        assert_eq!(
            formatted_tokens[0].1.text(&formatted),
            original_tokens[0].1.text(source)
        );
        assert!(formatted.ends_with("\ntype A = string;"), "{formatted}");
        assert_eq!(format_xenomorph(&formatted, &config), formatted);
        let incomplete = "##sql\r\n  SELECT  *\r\n";
        assert_eq!(format_xenomorph(incomplete, &config), incomplete);
    }
}
