#[derive(Debug, Clone)]
pub enum InlineSpan {
    Text(String),
    Bold(String),
    Italic(String),
    Code(String),
    /// Simple inline math (x^2, \theta, \Delta H) rendered fast in-line with pretty Unicode math
    InlinePrettyMath(String),
    /// Complex inline math (\frac, \sqrt, \sum, \int) rendered via Direct2D TeX box layout
    InlineComplexMath(String),
}

#[derive(Debug, Clone)]
pub enum MdBlock {
    Heading {
        level: u8,
        spans: Vec<InlineSpan>,
    },
    Paragraph(Vec<InlineSpan>),
    DisplayMath(String),
    CodeBlock {
        lang: String,
        code: String,
    },
    ListItem {
        ordered: bool,
        index: usize,
        indent: usize,
        spans: Vec<InlineSpan>,
    },
    Blockquote(Vec<InlineSpan>),
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Rule,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeTokenKind {
    Plain,
    Keyword,
    StringLit,
    Comment,
    Number,
    TypeName,
}

#[derive(Debug, Clone)]
pub struct CodeToken {
    pub kind: CodeTokenKind,
    pub text: String,
}

/// Streaming-safe Markdown + LaTeX parser. Gracefully renders partial blocks while AI streams.
pub fn parse_markdown(input: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = input.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block: ```lang
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim().to_string();
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() && !lines[i].trim().starts_with("```") {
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

        // Display math block: $$ ... $$ or \[ ... \]
        if trimmed.starts_with("$$") || trimmed.starts_with("\\[") {
            let is_bracket = trimmed.starts_with("\\[");
            let open = if is_bracket { "\\[" } else { "$$" };
            let close = if is_bracket { "\\]" } else { "$$" };
            let after_open = trimmed.strip_prefix(open).unwrap_or("");
            if let Some(inner) = after_open.strip_suffix(close) {
                if !inner.trim().is_empty() {
                    blocks.push(MdBlock::DisplayMath(inner.trim().to_string()));
                    i += 1;
                    continue;
                }
            }
            let mut math_lines = Vec::new();
            if !after_open.trim().is_empty() {
                math_lines.push(after_open.trim());
            }
            i += 1;
            while i < lines.len() {
                let l = lines[i].trim();
                if let Some(before_close) = l.strip_suffix(close) {
                    if !before_close.trim().is_empty() {
                        math_lines.push(before_close.trim());
                    }
                    i += 1;
                    break;
                }
                if l == close {
                    i += 1;
                    break;
                }
                math_lines.push(l);
                i += 1;
            }
            blocks.push(MdBlock::DisplayMath(math_lines.join(" ")));
            continue;
        }

        // Horizontal rule
        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            blocks.push(MdBlock::Rule);
            i += 1;
            continue;
        }

        // Headings (#, ##, ###)
        if trimmed.starts_with('#') {
            let level = trimmed.chars().take_while(|&c| c == '#').count().min(6) as u8;
            let content = trimmed[level as usize..].trim();
            if !content.is_empty() {
                blocks.push(MdBlock::Heading {
                    level,
                    spans: parse_inline(content),
                });
                i += 1;
                continue;
            }
        }

        // Blockquote
        if let Some(rest) = trimmed.strip_prefix('>') {
            let mut q = vec![rest.trim()];
            i += 1;
            while i < lines.len() {
                if let Some(r) = lines[i].trim().strip_prefix('>') {
                    q.push(r.trim());
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::Blockquote(parse_inline(&q.join(" "))));
            continue;
        }

        // Markdown Table
        if trimmed.contains('|')
            && i + 1 < lines.len()
            && is_table_separator(lines[i + 1].trim())
        {
            let headers = split_table_row(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() && lines[i].trim().contains('|') {
                let row = split_table_row(lines[i].trim());
                if !row.is_empty() {
                    rows.push(row);
                }
                i += 1;
            }
            blocks.push(MdBlock::Table { headers, rows });
            continue;
        }

        // Unordered list item
        let leading_spaces = line.chars().take_while(|&c| c == ' ').count();
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("• "))
        {
            blocks.push(MdBlock::ListItem {
                ordered: false,
                index: 0,
                indent: leading_spaces / 2,
                spans: parse_inline(rest),
            });
            i += 1;
            continue;
        }

        // Ordered list item (1. ...)
        if let Some((num, rest)) = parse_ordered_prefix(trimmed) {
            blocks.push(MdBlock::ListItem {
                ordered: true,
                index: num,
                indent: leading_spaces / 2,
                spans: parse_inline(rest),
            });
            i += 1;
            continue;
        }

        // Paragraph: join consecutive plain lines
        let mut para = vec![trimmed];
        i += 1;
        while i < lines.len() {
            let nt = lines[i].trim();
            if nt.is_empty()
                || nt.starts_with("```")
                || nt.starts_with("$$")
                || nt.starts_with("\\[")
                || nt.starts_with('#')
                || nt.starts_with('>')
                || nt.starts_with("- ")
                || nt.starts_with("* ")
                || nt == "---"
                || parse_ordered_prefix(nt).is_some()
            {
                break;
            }
            para.push(nt);
            i += 1;
        }
        blocks.push(MdBlock::Paragraph(parse_inline(&para.join(" "))));
    }

    blocks
}

fn is_table_separator(line: &str) -> bool {
    line.contains('-') && line.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

fn split_table_row(line: &str) -> Vec<String> {
    let s = line.trim().trim_start_matches('|').trim_end_matches('|');
    s.split('|')
        .map(|cell| inline_latex_to_pretty(cell.trim()))
        .collect()
}

fn parse_ordered_prefix(s: &str) -> Option<(usize, &str)> {
    let digits_len = s.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits_len == 0 || digits_len > 4 {
        return None;
    }
    let rest = &s[digits_len..];
    if let Some(after) = rest.strip_prefix(". ") {
        let num = s[..digits_len].parse::<usize>().ok()?;
        return Some((num, after));
    }
    None
}

/// Returns true if an equation needs full 2D TeX box typesetting (fractions, roots, matrices, big ops).
pub fn is_complex_math(latex: &str) -> bool {
    for kw in [
        "\\frac",
        "\\dfrac",
        "\\tfrac",
        "\\sqrt",
        "\\int",
        "\\oint",
        "\\sum",
        "\\prod",
        "\\lim",
        "\\binom",
        "\\begin{",
        "\\left",
        "\\overline",
        "\\vec",
        "\\hat",
    ] {
        if latex.contains(kw) {
            return true;
        }
    }
    false
}

/// Parses inline bold, italic, code, `$...$`, and `\(...\)` while guarding currency like `$50`.
pub fn parse_inline(text: &str) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    let mut buf = String::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;

    let flush_buf = |buf: &mut String, spans: &mut Vec<InlineSpan>| {
        if !buf.is_empty() {
            spans.push(InlineSpan::Text(std::mem::take(buf)));
        }
    };

    while i < bytes.len() {
        // Inline math \( ... \)
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            if let Some(end_rel) = text[i + 2..].find("\\)") {
                flush_buf(&mut buf, &mut spans);
                let math = text[i + 2..i + 2 + end_rel].trim();
                push_inline_math(math, &mut spans);
                i = i + 2 + end_rel + 2;
                continue;
            }
        }

        // Inline math $ ... $ (with currency guard: skip if `$50` has no closing `$` or starts with space)
        if bytes[i] == b'$' && !(i + 1 < bytes.len() && bytes[i + 1] == b'$') {
            if let Some(end_rel) = find_closing_dollar(&text[i + 1..]) {
                let inner = &text[i + 1..i + 1 + end_rel];
                if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                    flush_buf(&mut buf, &mut spans);
                    push_inline_math(inner, &mut spans);
                    i = i + 1 + end_rel + 1;
                    continue;
                }
            }
        }

        // Inline code `...`
        if bytes[i] == b'`' {
            if let Some(end_rel) = text[i + 1..].find('`') {
                flush_buf(&mut buf, &mut spans);
                spans.push(InlineSpan::Code(text[i + 1..i + 1 + end_rel].to_string()));
                i = i + 1 + end_rel + 1;
                continue;
            }
        }

        // Bold **...**
        if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'*' {
            if let Some(end_rel) = text[i + 2..].find("**") {
                flush_buf(&mut buf, &mut spans);
                spans.push(InlineSpan::Bold(text[i + 2..i + 2 + end_rel].to_string()));
                i = i + 2 + end_rel + 2;
                continue;
            }
        }

        // Italic *...*
        if bytes[i] == b'*' && (i + 1 >= bytes.len() || bytes[i + 1] != b' ') {
            if let Some(end_rel) = text[i + 1..].find('*') {
                if end_rel > 0 {
                    flush_buf(&mut buf, &mut spans);
                    spans.push(InlineSpan::Italic(text[i + 1..i + 1 + end_rel].to_string()));
                    i = i + 1 + end_rel + 1;
                    continue;
                }
            }
        }

        // Regular UTF-8 char
        let ch = text[i..].chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }

    flush_buf(&mut buf, &mut spans);
    spans
}

fn find_closing_dollar(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'$' && (i == 0 || bytes[i - 1] != b'\\') {
            // Currency guard: if followed immediately by a digit like "$50 to $60", reject
            if i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
                continue;
            }
            return Some(i);
        }
    }
    None
}

fn push_inline_math(math: &str, spans: &mut Vec<InlineSpan>) {
    if is_complex_math(math) {
        spans.push(InlineSpan::InlineComplexMath(math.to_string()));
    } else {
        spans.push(InlineSpan::InlinePrettyMath(inline_latex_to_pretty(math)));
    }
}

/// Fast Unicode pretty-math converter for simple inline math ($x^2$, $\Delta G^\circ$, $\text{H}_2\text{O}$).
pub fn inline_latex_to_pretty(input: &str) -> String {
    let mut s = input.trim().to_string();

    // Unwrap \text{...}, \mathrm{...}, \mathbf{...}, \mathit{...}
    for cmd in ["\\text{", "\\mathrm{", "\\mathbf{", "\\mathit{", "\\operatorname{"] {
        while let Some(pos) = s.find(cmd) {
            let start = pos + cmd.len();
            if let Some(end_rel) = find_matching_brace(&s[start..]) {
                let inner = s[start..start + end_rel].to_string();
                s.replace_range(pos..start + end_rel + 1, &inner);
            } else {
                break;
            }
        }
    }

    // Greek letters, physics/chemistry arrows, and operators
    let replacements = [
        ("\\rightleftharpoons", "⇌"),
        ("\\leftrightarrow", "↔"),
        ("\\Leftrightarrow", "⇔"),
        ("\\Rightarrow", "⇒"),
        ("\\rightarrow", "→"),
        ("\\leftarrow", "←"),
        ("\\implies", "⇒"),
        ("\\iff", "⇔"),
        ("\\to", "→"),
        ("\\varepsilon", "ε"),
        ("\\vartheta", "ϑ"),
        ("\\varphi", "φ"),
        ("\\alpha", "α"),
        ("\\beta", "β"),
        ("\\gamma", "γ"),
        ("\\delta", "δ"),
        ("\\epsilon", "ε"),
        ("\\zeta", "ζ"),
        ("\\eta", "η"),
        ("\\theta", "θ"),
        ("\\iota", "ι"),
        ("\\kappa", "κ"),
        ("\\lambda", "λ"),
        ("\\mu", "μ"),
        ("\\nu", "ν"),
        ("\\xi", "ξ"),
        ("\\pi", "π"),
        ("\\rho", "ρ"),
        ("\\sigma", "σ"),
        ("\\tau", "τ"),
        ("\\phi", "φ"),
        ("\\chi", "χ"),
        ("\\psi", "ψ"),
        ("\\omega", "ω"),
        ("\\Gamma", "Γ"),
        ("\\Delta", "Δ"),
        ("\\Theta", "Θ"),
        ("\\Lambda", "Λ"),
        ("\\Pi", "Π"),
        ("\\Sigma", "Σ"),
        ("\\Phi", "Φ"),
        ("\\Psi", "Ψ"),
        ("\\Omega", "Ω"),
        ("\\times", "×"),
        ("\\cdot", "·"),
        ("\\div", "÷"),
        ("\\pm", "±"),
        ("\\mp", "∓"),
        ("\\leq", "≤"),
        ("\\le", "≤"),
        ("\\geq", "≥"),
        ("\\ge", "≥"),
        ("\\neq", "≠"),
        ("\\ne", "≠"),
        ("\\approx", "≈"),
        ("\\equiv", "≡"),
        ("\\propto", "∝"),
        ("\\infty", "∞"),
        ("\\partial", "∂"),
        ("\\nabla", "∇"),
        ("\\circ", "°"),
        ("\\degree", "°"),
        ("\\in", "∈"),
        ("\\notin", "∉"),
        ("\\subset", "⊂"),
        ("\\cup", "∪"),
        ("\\cap", "∩"),
        ("\\forall", "∀"),
        ("\\exists", "∃"),
        ("\\perp", "⊥"),
        ("\\parallel", "∥"),
        ("\\angle", "∠"),
        ("\\,", " "),
        ("\\;", " "),
        ("\\!", ""),
        ("\\quad", "  "),
    ];
    for (k, v) in replacements {
        s = s.replace(k, v);
    }

    // Convert ^ and _ scripts to Unicode superscripts / subscripts where representable
    convert_scripts_unicode(&s)
}

fn find_matching_brace(s: &str) -> Option<usize> {
    let mut depth = 1usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn convert_scripts_unicode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if (chars[i] == '^' || chars[i] == '_') && i + 1 < chars.len() {
            let is_sup = chars[i] == '^';
            let (group, next_i) = if chars[i + 1] == '{' {
                let mut depth = 1;
                let mut j = i + 2;
                let mut g = String::new();
                while j < chars.len() && depth > 0 {
                    if chars[j] == '{' {
                        depth += 1;
                    } else if chars[j] == '}' {
                        depth -= 1;
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    g.push(chars[j]);
                    j += 1;
                }
                (g, j)
            } else {
                (chars[i + 1].to_string(), i + 2)
            };

            let mapped: Option<String> = group
                .chars()
                .map(|c| if is_sup { to_sup(c) } else { to_sub(c) })
                .collect();
            if let Some(m) = mapped {
                out.push_str(&m);
            } else {
                out.push(chars[i]);
                out.push_str(&group);
            }
            i = next_i;
            continue;
        }
        if chars[i] != '{' && chars[i] != '}' {
            out.push(chars[i]);
        }
        i += 1;
    }
    out
}

fn to_sup(c: char) -> Option<char> {
    Some(match c {
        '0' => '⁰', '1' => '¹', '2' => '²', '3' => '³', '4' => '⁴',
        '5' => '⁵', '6' => '⁶', '7' => '⁷', '8' => '⁸', '9' => '⁹',
        '+' => '⁺', '-' => '⁻', '=' => '⁼', '(' => '⁽', ')' => '⁾',
        'n' => 'ⁿ', 'i' => 'ⁱ', 'x' => 'ˣ', 'y' => 'ʸ', 'k' => 'ᵏ',
        't' => 'ᵗ', '°' => '°', ' ' => ' ',
        _ => return None,
    })
}

fn to_sub(c: char) -> Option<char> {
    Some(match c {
        '0' => '₀', '1' => '₁', '2' => '₂', '3' => '₃', '4' => '₄',
        '5' => '₅', '6' => '₆', '7' => '₇', '8' => '₈', '9' => '₉',
        '+' => '₊', '-' => '₋', '=' => '₌', '(' => '₍', ')' => '₎',
        'a' => 'ₐ', 'e' => 'ₑ', 'h' => 'ₕ', 'i' => 'ᵢ', 'j' => 'ⱼ',
        'k' => 'ₖ', 'l' => 'ₗ', 'm' => 'ₘ', 'n' => 'ₙ', 'o' => 'ₒ',
        'p' => 'ₚ', 'r' => 'ᵣ', 's' => 'ₛ', 't' => 'ₜ', 'u' => 'ᵤ',
        'v' => 'ᵥ', 'x' => 'ₓ', ' ' => ' ',
        _ => return None,
    })
}

/// Lightweight syntax highlighter for code blocks (Rust, Python, C/C++, JS/TS, Java, SQL).
pub fn tokenize_code_line(line: &str) -> Vec<CodeToken> {
    const KEYWORDS: &[&str] = &[
        "fn", "let", "mut", "pub", "struct", "enum", "impl", "trait", "match", "if", "else",
        "for", "while", "loop", "return", "use", "mod", "const", "static", "async", "await",
        "def", "class", "import", "from", "as", "try", "except", "with", "yield", "lambda",
        "int", "float", "double", "void", "char", "bool", "auto", "nullptr", "true", "false",
        "None", "True", "False", "function", "var", "new", "switch", "case", "break", "continue",
        "SELECT", "FROM", "WHERE", "INSERT", "UPDATE", "DELETE", "JOIN", "GROUP", "ORDER",
    ];

    let mut tokens = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        // Line comment // or #
        if (chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '/')
            || (chars[i] == '#' && (i == 0 || chars[i - 1].is_whitespace()))
        {
            tokens.push(CodeToken {
                kind: CodeTokenKind::Comment,
                text: chars[i..].iter().collect(),
            });
            break;
        }

        // String literal
        if chars[i] == '"' || chars[i] == '\'' {
            let q = chars[i];
            let start = i;
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 2;
                    continue;
                }
                if chars[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            tokens.push(CodeToken {
                kind: CodeTokenKind::StringLit,
                text: chars[start..i].iter().collect(),
            });
            continue;
        }

        // Number
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_')
            {
                i += 1;
            }
            tokens.push(CodeToken {
                kind: CodeTokenKind::Number,
                text: chars[start..i].iter().collect(),
            });
            continue;
        }

        // Identifier / Keyword / Type
        if chars[i].is_ascii_alphabetic() || chars[i] == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let kind = if KEYWORDS.contains(&word.as_str()) {
                CodeTokenKind::Keyword
            } else if word.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                CodeTokenKind::TypeName
            } else {
                CodeTokenKind::Plain
            };
            tokens.push(CodeToken { kind, text: word });
            continue;
        }

        // Plain punctuation / whitespace
        let start = i;
        i += 1;
        while i < chars.len()
            && !chars[i].is_ascii_alphanumeric()
            && chars[i] != '_'
            && chars[i] != '"'
            && chars[i] != '\''
            && chars[i] != '/'
            && chars[i] != '#'
        {
            i += 1;
        }
        tokens.push(CodeToken {
            kind: CodeTokenKind::Plain,
            text: chars[start..i].iter().collect(),
        });
    }

    tokens
}
