//! Coloration syntaxique légère pour l'éditeur du mode développeur.
//!
//! Pas d'analyseur complet : un découpage en jetons (commentaires, chaînes,
//! nombres, mots-clés, types, appels de fonction) suffisant pour la plupart
//! des langages courants, sans dépendance supplémentaire.
//!
//! Distinct de `format::highlight` (vue d'une sortie de commande) : ici le texte
//! est un fichier en cours d'édition, il doit être rendu octet pour octet (pas
//! de réalignement des tableaux markdown) et recoloré à chaque frappe.

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId};

#[derive(Clone, Copy)]
pub struct Palette {
    pub text: Color32,
    pub keyword: Color32,
    pub string: Color32,
    pub comment: Color32,
    pub number: Color32,
    pub kind: Color32,
    pub func: Color32,
    pub punct: Color32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tok {
    Text,
    Keyword,
    String,
    Comment,
    Number,
    Kind,
    Func,
    Punct,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Code,
    Markdown,
    Markup,
    Plain,
}

struct Lang {
    mode: Mode,
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    quotes: &'static [char],
    /// Chaînes sur plusieurs lignes « """ » (Python).
    triple: bool,
    keywords: &'static [&'static str],
}

const RUST: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for", "if", "impl", "in",
    "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "Some", "None", "Ok", "Err",
];
const JS: &[&str] = &[
    "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger", "default", "delete", "do", "else", "export", "extends",
    "false", "finally", "for", "from", "function", "if", "import", "in", "instanceof", "let", "new", "null", "of", "return", "static", "super",
    "switch", "this", "throw", "true", "try", "typeof", "undefined", "var", "void", "while", "yield", "interface", "type", "enum", "implements",
    "private", "public", "protected", "readonly", "as", "declare", "namespace", "abstract", "keyof",
];
const PY: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "False", "finally", "for",
    "from", "global", "if", "import", "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True", "try", "while",
    "with", "yield", "self", "match", "case",
];
const C: &[&str] = &[
    "auto", "break", "case", "char", "const", "continue", "default", "do", "double", "else", "enum", "extern", "float", "for", "goto", "if",
    "int", "long", "register", "return", "short", "signed", "sizeof", "static", "struct", "switch", "typedef", "union", "unsigned", "void",
    "volatile", "while", "class", "namespace", "template", "public", "private", "protected", "virtual", "new", "delete", "true", "false",
    "nullptr", "this", "using", "bool", "include", "define", "ifdef", "ifndef", "endif", "pragma",
];
const GO: &[&str] = &[
    "break", "case", "chan", "const", "continue", "default", "defer", "else", "fallthrough", "for", "func", "go", "goto", "if", "import",
    "interface", "map", "package", "range", "return", "select", "struct", "switch", "type", "var", "nil", "true", "false",
];
const JAVA: &[&str] = &[
    "abstract", "boolean", "break", "case", "catch", "class", "const", "continue", "default", "do", "else", "enum", "extends", "final",
    "finally", "for", "fun", "if", "implements", "import", "in", "instanceof", "interface", "is", "new", "null", "object", "override",
    "package", "private", "protected", "public", "return", "static", "super", "switch", "this", "throw", "try", "val", "var", "void",
    "when", "while", "true", "false", "let", "func", "guard", "struct", "protocol", "extension", "self", "nil",
];
const SH: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac", "in", "function", "return", "local", "export",
    "echo", "exit", "set", "unset", "source", "alias", "cd", "true", "false", "param", "foreach", "begin", "end",
];
const PHP: &[&str] = &[
    "function", "class", "public", "private", "protected", "static", "return", "if", "else", "elseif", "foreach", "for", "while", "new",
    "echo", "namespace", "use", "extends", "implements", "true", "false", "null", "array", "fn", "match", "const", "try", "catch", "throw",
];
const RUBY: &[&str] = &[
    "def", "end", "class", "module", "if", "elsif", "else", "unless", "while", "until", "do", "return", "yield", "begin", "rescue", "ensure",
    "true", "false", "nil", "self", "require", "attr_accessor", "puts", "then", "when", "case",
];
const SQL: &[&str] = &[
    "select", "from", "where", "insert", "into", "values", "update", "set", "delete", "create", "table", "drop", "alter", "join", "left",
    "right", "inner", "outer", "on", "group", "by", "order", "limit", "and", "or", "not", "null", "primary", "key", "as", "index", "SELECT",
    "FROM", "WHERE", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE", "CREATE", "TABLE", "JOIN", "ON", "GROUP", "BY", "ORDER", "AND",
    "OR", "NOT", "NULL", "AS", "LIMIT",
];
const CONF: &[&str] = &["true", "false", "null", "yes", "no", "on", "off", "True", "False"];
const CSS: &[&str] = &["important", "media", "import", "keyframes", "from", "to", "root"];

fn lang_for(ext: &str) -> Lang {
    let code = |line, block, keywords| Lang { mode: Mode::Code, line, block, quotes: &['"', '\'', '`'], triple: false, keywords };
    match ext {
        "rs" => Lang { quotes: &['"'], ..code(&["//"], Some(("/*", "*/")), RUST) },
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "vue" | "svelte" => code(&["//"], Some(("/*", "*/")), JS),
        "json" | "jsonc" | "json5" => Lang { quotes: &['"'], ..code(&["//"], Some(("/*", "*/")), CONF) },
        "py" | "pyi" | "pyw" => Lang { triple: true, ..code(&["#"], None, PY) },
        "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "cs" | "m" | "mm" | "zig" | "dart" => {
            Lang { quotes: &['"', '\''], ..code(&["//", "#"], Some(("/*", "*/")), C) }
        }
        "go" => code(&["//"], Some(("/*", "*/")), GO),
        "java" | "kt" | "kts" | "scala" | "swift" | "groovy" | "gradle" => code(&["//"], Some(("/*", "*/")), JAVA),
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "psm1" | "bat" | "cmd" | "env" | "zshrc" | "bashrc" | "profile" => {
            Lang { quotes: &['"', '\''], ..code(&["#", "::", "REM "], None, SH) }
        }
        "php" => code(&["//", "#"], Some(("/*", "*/")), PHP),
        "rb" | "rake" | "gemspec" => Lang { quotes: &['"', '\''], ..code(&["#"], None, RUBY) },
        "lua" => Lang { quotes: &['"', '\''], ..code(&["--"], Some(("--[[", "]]")), RUBY) },
        "sql" => Lang { quotes: &['"', '\''], ..code(&["--"], Some(("/*", "*/")), SQL) },
        "toml" | "ini" | "cfg" | "conf" | "properties" | "yaml" | "yml" | "dockerfile" | "makefile" | "mk" | "cmake" | "gitignore"
        | "editorconfig" | "lock" => Lang { quotes: &['"', '\''], ..code(&["#", ";"], None, CONF) },
        "css" | "scss" | "sass" | "less" => Lang { quotes: &['"', '\''], ..code(&["//"], Some(("/*", "*/")), CSS) },
        "html" | "htm" | "xml" | "svg" | "xaml" | "plist" | "csproj" => {
            Lang { mode: Mode::Markup, line: &[], block: Some(("<!--", "-->")), quotes: &['"', '\''], triple: false, keywords: &[] }
        }
        "md" | "markdown" | "mdx" => Lang { mode: Mode::Markdown, line: &[], block: None, quotes: &[], triple: false, keywords: &[] },
        _ => Lang { mode: Mode::Plain, line: &[], block: None, quotes: &[], triple: false, keywords: &[] },
    }
}

/// Langage déduit du nom de fichier (extension, ou nom comme « Makefile »).
pub fn ext_of(path: &std::path::Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match name.as_str() {
        "makefile" | "gnumakefile" => return "makefile".into(),
        "dockerfile" | "containerfile" => return "dockerfile".into(),
        "cargo.lock" => return "toml".into(),
        ".zshrc" | ".bashrc" | ".profile" | ".bash_profile" | ".zprofile" => return "sh".into(),
        ".gitignore" | ".dockerignore" | ".npmignore" => return "gitignore".into(),
        _ => {}
    }
    if name.starts_with(".env") {
        return "env".into();
    }
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// Découpe le texte en (début, fin, jeton) en octets.
pub fn tokenize(text: &str, ext: &str) -> Vec<(usize, usize, Tok)> {
    let lang = lang_for(ext);
    let mut out: Vec<(usize, usize, Tok)> = Vec::new();
    let mut push = |s: usize, e: usize, t: Tok| {
        if e <= s {
            return;
        }
        match out.last_mut() {
            Some(last) if last.2 == t && last.1 == s => last.1 = e,
            _ => out.push((s, e, t)),
        }
    };
    let b = text.as_bytes();
    let n = b.len();
    match lang.mode {
        Mode::Plain => push(0, n, Tok::Text),
        Mode::Markdown => markdown(text, &mut push),
        Mode::Markup => {
            let mut i = 0;
            while i < n {
                if text[i..].starts_with("<!--") {
                    let e = text[i..].find("-->").map(|p| i + p + 3).unwrap_or(n);
                    push(i, e, Tok::Comment);
                    i = e;
                } else if b[i] == b'<' {
                    // Balise : nom en mot-clé, attributs en types, valeurs en chaînes.
                    let end = text[i..].find('>').map(|p| i + p + 1).unwrap_or(n);
                    let mut j = i;
                    push(j, j + 1, Tok::Punct);
                    j += 1;
                    let name_end = j + text[j..end].find(|c: char| c.is_whitespace() || c == '>' || c == '/').unwrap_or(end - j);
                    let name_end = if name_end == j && j < end && b[j] == b'/' { j + 1 + text[j + 1..end].find(|c: char| c.is_whitespace() || c == '>').unwrap_or(end - j - 1) } else { name_end };
                    push(j, name_end, Tok::Keyword);
                    j = name_end;
                    while j < end {
                        let c = b[j];
                        if c == b'"' || c == b'\'' {
                            let close = text[j + 1..end].find(c as char).map(|p| j + 1 + p + 1).unwrap_or(end);
                            push(j, close, Tok::String);
                            j = close;
                        } else if c.is_ascii_alphabetic() {
                            let e = j + text[j..end].find(|c: char| !(c.is_alphanumeric() || c == '-' || c == ':' || c == '_')).unwrap_or(end - j);
                            push(j, e, Tok::Kind);
                            j = e;
                        } else {
                            push(j, j + 1, Tok::Punct);
                            j += 1;
                        }
                    }
                    i = end;
                } else {
                    let e = text[i..].find('<').map(|p| i + p).unwrap_or(n);
                    push(i, e, Tok::Text);
                    i = e;
                }
            }
        }
        Mode::Code => {
            let mut i = 0;
            let mut line_start = true;
            while i < n {
                let rest = &text[i..];
                let c = b[i];
                if let Some((open, close)) = lang.block {
                    if let Some(body) = rest.strip_prefix(open) {
                        let e = body.find(close).map(|p| i + open.len() + p + close.len()).unwrap_or(n);
                        push(i, e, Tok::Comment);
                        i = e;
                        continue;
                    }
                }
                // « # » n'est un commentaire qu'en début de mot (pas « a#b », ni « #[derive] » en Rust).
                if let Some(lc) = lang.line.iter().find(|l| rest.starts_with(**l)) {
                    let is_hash = *lc == "#";
                    let ok = !is_hash || i == 0 || b[i - 1].is_ascii_whitespace();
                    let rem = lc.starts_with("REM") || *lc == "::";
                    if ok && (!rem || line_start) {
                        let e = rest.find('\n').map(|p| i + p).unwrap_or(n);
                        push(i, e, Tok::Comment);
                        i = e;
                        continue;
                    }
                }
                if lang.triple && (rest.starts_with("\"\"\"") || rest.starts_with("'''")) {
                    let q = &rest[..3];
                    let e = rest[3..].find(q).map(|p| i + 3 + p + 3).unwrap_or(n);
                    push(i, e, Tok::String);
                    i = e;
                    continue;
                }
                if lang.quotes.contains(&(c as char)) {
                    // Rust : 'a (durée de vie) n'est pas une chaîne.
                    let mut j = i + 1;
                    let mut closed = false;
                    while j < n {
                        if b[j] == b'\\' {
                            j += 2;
                            continue;
                        }
                        if b[j] == c {
                            closed = true;
                            j += 1;
                            break;
                        }
                        if b[j] == b'\n' && c != b'`' {
                            break;
                        }
                        j += 1;
                    }
                    let j = j.min(n);
                    if closed || c == b'"' || c == b'`' {
                        push(i, j, Tok::String);
                        i = j;
                        line_start = false;
                        continue;
                    }
                    push(i, i + 1, Tok::Punct);
                    i += 1;
                    continue;
                }
                if c.is_ascii_digit() {
                    let e = i + rest.find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '.' || ch == '_')).unwrap_or(rest.len());
                    push(i, e, Tok::Number);
                    i = e;
                    line_start = false;
                    continue;
                }
                if c.is_ascii_alphabetic() || c == b'_' || c == b'$' || c == b'@' || c >= 0x80 {
                    let e = i + rest
                        .char_indices()
                        .skip(1)
                        .find(|(_, ch)| !(ch.is_alphanumeric() || *ch == '_' || *ch == '$'))
                        .map(|(p, _)| p)
                        .unwrap_or(rest.len());
                    let word = &text[i..e];
                    let after = text[e..].trim_start_matches([' ', '\t']).chars().next();
                    let tok = if lang.keywords.contains(&word) || (ext == "sql" && lang.keywords.contains(&word.to_ascii_lowercase().as_str())) {
                        Tok::Keyword
                    } else if after == Some('(') || (ext == "rs" && after == Some('!')) {
                        Tok::Func
                    } else if word.chars().next().is_some_and(|ch| ch.is_uppercase())
                        // Clé d'un fichier de configuration (« nom = … », « nom: … »).
                        || (matches!(ext, "toml" | "ini" | "cfg" | "conf" | "yaml" | "yml" | "properties" | "env")
                            && line_start
                            && matches!(after, Some('=') | Some(':')))
                    {
                        Tok::Kind
                    } else {
                        Tok::Text
                    };
                    push(i, e, tok);
                    i = e;
                    line_start = false;
                    continue;
                }
                let ch_len = rest.chars().next().map(|ch| ch.len_utf8()).unwrap_or(1);
                if c == b'\n' {
                    line_start = true;
                } else if !c.is_ascii_whitespace() {
                    line_start = false;
                }
                let tok = if c.is_ascii_punctuation() { Tok::Punct } else { Tok::Text };
                push(i, i + ch_len, tok);
                i += ch_len;
            }
        }
    }
    out
}

fn markdown(text: &str, push: &mut impl FnMut(usize, usize, Tok)) {
    let mut pos = 0;
    let mut fence = false;
    for line in text.split_inclusive('\n') {
        let start = pos;
        pos += line.len();
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = !fence;
            push(start, pos, Tok::Comment);
            continue;
        }
        if fence {
            push(start, pos, Tok::String);
            continue;
        }
        if trimmed.starts_with('#') {
            push(start, pos, Tok::Keyword);
            continue;
        }
        if trimmed.starts_with('>') {
            push(start, pos, Tok::Comment);
            continue;
        }
        let mut i = start;
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
            push(i, start + indent + 1, Tok::Punct);
            i = start + indent + 1;
        }
        let b = text.as_bytes();
        while i < pos {
            let rest = &text[i..pos];
            if let Some(body) = rest.strip_prefix('`') {
                let e = body.find('`').map(|p| i + p + 2).unwrap_or(pos);
                push(i, e, Tok::String);
                i = e;
            } else if rest.starts_with("**") || rest.starts_with("__") {
                let m = &rest[..2];
                let e = rest[2..].find(m).map(|p| i + 2 + p + 2).unwrap_or(pos);
                push(i, e, Tok::Kind);
                i = e;
            } else if rest.starts_with('[') {
                match rest.find("](").and_then(|p| rest[p..].find(')').map(|q| p + q + 1)) {
                    Some(e) => {
                        push(i, i + e, Tok::Func);
                        i += e;
                    }
                    None => {
                        push(i, i + 1, Tok::Text);
                        i += 1;
                    }
                }
            } else if b[i] == b'|' {
                push(i, i + 1, Tok::Punct);
                i += 1;
            } else {
                let e = i + rest.find(['`', '*', '_', '[', '|']).filter(|p| *p > 0).unwrap_or(rest.len());
                push(i, e, Tok::Text);
                i = e;
            }
        }
    }
}

/// Mise en page colorée pour `TextEdit::layouter`.
/// `wrap` : largeur de retour à la ligne (`f32::INFINITY` = jamais).
pub fn layout(text: &str, ext: &str, font: FontId, pal: &Palette, wrap: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap;
    // Au-delà, la coloration coûterait trop à chaque frame : texte brut.
    const LIMIT: usize = 400_000;
    let (colored, plain) = if text.len() > LIMIT {
        let mut cut = LIMIT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.split_at(cut)
    } else {
        (text, "")
    };
    for (s, e, tok) in tokenize(colored, ext) {
        let color = match tok {
            Tok::Text => pal.text,
            Tok::Keyword => pal.keyword,
            Tok::String => pal.string,
            Tok::Comment => pal.comment,
            Tok::Number => pal.number,
            Tok::Kind => pal.kind,
            Tok::Func => pal.func,
            Tok::Punct => pal.punct,
        };
        let mut fmt = TextFormat::simple(font.clone(), color);
        if tok == Tok::Comment {
            fmt.italics = true;
        }
        job.append(&colored[s..e], 0.0, fmt);
    }
    if !plain.is_empty() {
        job.append(plain, 0.0, TextFormat::simple(font, pal.text));
    }
    job
}

/// Rend transparents les octets `hidden` (intervalles triés) : les ligatures sont
/// dessinées par-dessus, à la place de ces caractères.
pub fn hide(job: &LayoutJob, hidden: &[(usize, usize)]) -> LayoutJob {
    if hidden.is_empty() {
        return job.clone();
    }
    let mut out = LayoutJob { text: job.text.clone(), wrap: job.wrap.clone(), ..Default::default() };
    out.halign = job.halign;
    out.justify = job.justify;
    out.break_on_newline = job.break_on_newline;
    out.first_row_min_height = job.first_row_min_height;
    out.round_output_to_gui = job.round_output_to_gui;
    let mut h = 0;
    for sec in &job.sections {
        let (mut s, e) = (sec.byte_range.start, sec.byte_range.end);
        while s < e {
            while h < hidden.len() && hidden[h].1 <= s {
                h += 1;
            }
            let (cut, invisible) = match hidden.get(h) {
                Some(&(hs, he)) if hs <= s => (he.min(e), true),
                Some(&(hs, _)) if hs < e => (hs, false),
                _ => (e, false),
            };
            let mut format = sec.format.clone();
            if invisible {
                format.color = Color32::TRANSPARENT;
            }
            out.sections.push(egui::text::LayoutSection { leading_space: if s == sec.byte_range.start { sec.leading_space } else { 0.0 }, byte_range: s..cut, format });
            s = cut;
        }
    }
    out
}

/// Le texte à l'octet `byte` est-il en italique (commentaires) ?
pub fn italic_at(job: &LayoutJob, byte: usize) -> bool {
    job.sections.iter().find(|s| s.byte_range.contains(&byte)).is_some_and(|s| s.format.italics)
}

/// Couleur du texte à l'octet `byte` d'une mise en page.
pub fn color_at(job: &LayoutJob, byte: usize) -> Color32 {
    job.sections.iter().find(|s| s.byte_range.contains(&byte)).map(|s| s.format.color).unwrap_or(Color32::GRAY)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks<'a>(text: &'a str, ext: &str) -> Vec<(&'a str, Tok)> {
        tokenize(text, ext).into_iter().filter(|t| t.2 != Tok::Text && t.2 != Tok::Punct).map(|(s, e, t)| (&text[s..e], t)).collect()
    }

    #[test]
    fn covers_everything() {
        for (text, ext) in [("fn main() { let s = \"é\"; } // fin", "rs"), ("# T\n**b** `c` [l](u)", "md"), ("<a href=\"x\">é</a>", "html"), ("x = 1", "")] {
            let t = tokenize(text, ext);
            assert_eq!(t.first().map(|x| x.0), Some(0));
            assert_eq!(t.last().map(|x| x.1), Some(text.len()), "{ext}");
            assert!(t.windows(2).all(|w| w[0].1 == w[1].0), "{ext}");
        }
    }

    #[test]
    fn hiding() {
        let pal = Palette { text: Color32::WHITE, keyword: Color32::RED, string: Color32::GREEN, comment: Color32::GRAY, number: Color32::YELLOW, kind: Color32::BLUE, func: Color32::BLUE, punct: Color32::GRAY };
        let job = layout("a -> b", "rs", FontId::monospace(12.0), &pal, f32::INFINITY);
        let hidden = hide(&job, &[(2, 4)]);
        let total: usize = hidden.sections.iter().map(|s| s.byte_range.len()).sum();
        assert_eq!(total, 6);
        assert_eq!(color_at(&hidden, 2), Color32::TRANSPARENT);
        assert_eq!(color_at(&hidden, 3), Color32::TRANSPARENT);
        assert_ne!(color_at(&hidden, 0), Color32::TRANSPARENT);
        assert_ne!(color_at(&hidden, 5), Color32::TRANSPARENT);
    }

    #[test]
    fn rust() {
        let t = toks("pub fn f(x: &'a str) -> Vec<u8> { println!(\"hi\"); 42 } // c", "rs");
        assert!(t.contains(&("pub", Tok::Keyword)));
        assert!(t.contains(&("f", Tok::Func)));
        assert!(t.contains(&("Vec", Tok::Kind)));
        assert!(t.contains(&("println", Tok::Func)));
        assert!(t.contains(&("\"hi\"", Tok::String)));
        assert!(t.contains(&("42", Tok::Number)));
        assert!(t.contains(&("// c", Tok::Comment)));
        assert!(!t.iter().any(|(s, tok)| *tok == Tok::String && s.contains("a>")));
    }

    #[test]
    fn python_and_shell() {
        let t = toks("def f():\n    \"\"\"doc\nmore\"\"\"\n    return None  # note", "py");
        assert!(t.contains(&("def", Tok::Keyword)));
        assert!(t.contains(&("\"\"\"doc\nmore\"\"\"", Tok::String)));
        assert!(t.contains(&("# note", Tok::Comment)));
        let t = toks("echo \"a#b\" # vrai commentaire", "sh");
        assert!(t.contains(&("\"a#b\"", Tok::String)));
        assert!(t.contains(&("# vrai commentaire", Tok::Comment)));
    }

    #[test]
    fn markdown_and_conf() {
        let t = toks("# Titre\nDu **gras** et `code`.\n```\nx\n```\n", "md");
        assert!(t.contains(&("# Titre\n", Tok::Keyword)));
        assert!(t.contains(&("**gras**", Tok::Kind)));
        assert!(t.contains(&("`code`", Tok::String)));
        let t = toks("name = \"nova\"\nok = true\n", "toml");
        assert!(t.contains(&("name", Tok::Kind)));
        assert!(t.contains(&("true", Tok::Keyword)));
        assert_eq!(ext_of(std::path::Path::new("/x/Makefile")), "makefile");
        assert_eq!(ext_of(std::path::Path::new("/x/.env.local")), "env");
    }
}
