//! Icônes des fichiers et dossiers (mode développeur).
//!
//! Trois choix, dans Réglages → Mode développeur :
//! - « simple » : contours monochromes (l'ancien affichage) ;
//! - « builtin » (par défaut) : jeu intégré, dessiné par NovaTerm (aucun fichier,
//!   aucun téléchargement) : une couleur et un pictogramme ou un badge par type ;
//! - un thème d'icônes au **format VS Code** (SVG ou PNG) : soit téléchargé depuis
//!   un catalogue (`index.json`, par défaut celui du dépôt NovaTerm sur GitHub),
//!   soit posé dans le dossier de configuration `icon-themes/<id>/`.
//!
//! Un thème téléchargé n'est pas récupéré en entier : seule sa table (le
//! manifeste) l'est, puis chaque icône **au moment où elle s'affiche**, une seule
//! fois (cache sur le disque). Tout se fait en arrière-plan : en attendant, c'est
//! l'icône intégrée qui s'affiche, et rien ne bloque l'interface.
//!
//! Sécurité : HTTPS seulement (HTTP accepté pour 127.0.0.1, pour essayer un thème
//! en local), tailles limitées, chemins d'icônes vérifiés (aucune sortie du dossier
//! du thème), SVG dessinés sans charger aucune ressource extérieure.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2};

pub const DEFAULT_CATALOG: &str = "https://raw.githubusercontent.com/Clarco-Mada-digital/novaterm/main/icon-themes/index.json";

// ---------------------------------------------------------------------------
// Jeu intégré
// ---------------------------------------------------------------------------

/// Dessin d'une icône intégrée.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Glyph {
    Folder,
    /// Badge arrondi avec un court libellé (langages).
    Badge(&'static str),
    Doc,
    Text,
    Image,
    Audio,
    Video,
    Archive,
    Lock,
    Key,
    Database,
    Gear,
    Terminal,
    Git,
    Info,
    Table,
    Package,
    License,
    Container,
    Nova,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Builtin {
    pub glyph: Glyph,
    /// None : couleur d'accent du thème (dossiers ordinaires).
    pub color: Option<[u8; 3]>,
}

const fn b(glyph: Glyph, c: u32) -> Builtin {
    Builtin { glyph, color: Some([(c >> 16) as u8, (c >> 8) as u8, c as u8]) }
}

/// Couleurs (inspirées de celles des langages sur GitHub).
mod c {
    pub const JS: u32 = 0xf1d84b;
    pub const TS: u32 = 0x3178c6;
    pub const RUST: u32 = 0xdea584;
    pub const PY: u32 = 0x3d7ab8;
    pub const GO: u32 = 0x00add8;
    pub const C: u32 = 0x6e8fb8;
    pub const CPP: u32 = 0xf34b7d;
    pub const CS: u32 = 0x8a5bd6;
    pub const JAVA: u32 = 0xe76f00;
    pub const KOTLIN: u32 = 0xa97bff;
    pub const SWIFT: u32 = 0xf05138;
    pub const RUBY: u32 = 0xcc342d;
    pub const PHP: u32 = 0x777bb4;
    pub const HTML: u32 = 0xe44d26;
    pub const CSS: u32 = 0x2965f1;
    pub const SASS: u32 = 0xcd6799;
    pub const JSON: u32 = 0xcbcb41;
    pub const YAML: u32 = 0xcb4f4f;
    pub const TOML: u32 = 0x9c4221;
    pub const XML: u32 = 0xe37933;
    pub const MD: u32 = 0x519aba;
    pub const SHELL: u32 = 0x4eaa25;
    pub const DATA: u32 = 0x7fae42;
    pub const IMAGE: u32 = 0xa074c4;
    pub const AUDIO: u32 = 0xe0457b;
    pub const VIDEO: u32 = 0xfd971f;
    pub const ARCHIVE: u32 = 0xafb42b;
    pub const LOCK: u32 = 0x8d9aa5;
    pub const KEY: u32 = 0xe8b33a;
    pub const CONFIG: u32 = 0x7f8c99;
    pub const DOC: u32 = 0x9aa5b1;
    pub const GIT: u32 = 0xf05032;
    pub const DOCKER: u32 = 0x2496ed;
    pub const PDF: u32 = 0xe5252a;
    pub const WORD: u32 = 0x2b579a;
    pub const EXCEL: u32 = 0x217346;
    pub const PPT: u32 = 0xd24726;
    pub const FONT: u32 = 0xe06c75;
    pub const BIN: u32 = 0x6d8086;
    pub const DB: u32 = 0xdad8d8;
    pub const LUA: u32 = 0x2c2d72;
    pub const VUE: u32 = 0x41b883;
    pub const SVELTE: u32 = 0xff3e00;
    pub const DART: u32 = 0x00b4ab;
    pub const ELIXIR: u32 = 0x6e4a7e;
    pub const HASKELL: u32 = 0x5e5086;
    pub const SCALA: u32 = 0xc22d40;
    pub const CLOJURE: u32 = 0x63b132;
    pub const ZIG: u32 = 0xec915c;
    pub const NIX: u32 = 0x7e7eff;
    pub const R: u32 = 0x198ce7;
    pub const JULIA: u32 = 0xa270ba;
    pub const ERLANG: u32 = 0xb83998;
    pub const OCAML: u32 = 0xef7a08;
    pub const PERL: u32 = 0x39457e;
    pub const SQL: u32 = 0xe38c00;
    pub const WASM: u32 = 0x654ff0;
    pub const GRAPHQL: u32 = 0xe10098;
    pub const SOLIDITY: u32 = 0xaa6746;
    pub const ASM: u32 = 0x6e4c13;
    pub const TEX: u32 = 0x3d6117;
    pub const NOVA: u32 = 0x7aa2f7;
}

/// Langages et formats par extension (en minuscules, sans le point).
fn by_extension(ext: &str) -> Option<Builtin> {
    use Glyph::*;
    Some(match ext {
        // Web
        "js" | "mjs" | "cjs" => b(Badge("JS"), c::JS),
        "jsx" => b(Badge("JSX"), 0x61dafb),
        "ts" | "mts" | "cts" => b(Badge("TS"), c::TS),
        "tsx" => b(Badge("TSX"), 0x61dafb),
        "d.ts" => b(Badge("DTS"), c::TS),
        "html" | "htm" | "xhtml" => b(Badge("<>"), c::HTML),
        "css" => b(Badge("#"), c::CSS),
        "scss" | "sass" => b(Badge("S"), c::SASS),
        "less" => b(Badge("LE"), 0x1d365d),
        "styl" => b(Badge("ST"), 0xff6347),
        "vue" => b(Badge("V"), c::VUE),
        "svelte" => b(Badge("S"), c::SVELTE),
        "astro" => b(Badge("A"), 0xff5d01),
        "wasm" | "wat" => b(Badge("WA"), c::WASM),
        "graphql" | "gql" => b(Badge("GQ"), c::GRAPHQL),
        "hbs" | "handlebars" | "mustache" | "ejs" | "pug" | "jade" | "njk" | "twig" | "liquid" | "jinja" | "j2" => b(Badge("{%"), 0xa0a0a0),
        // Systèmes
        "rs" => b(Badge("RS"), c::RUST),
        "go" => b(Badge("GO"), c::GO),
        "c" => b(Badge("C"), c::C),
        "h" => b(Badge("H"), c::C),
        "cpp" | "cc" | "cxx" | "c++" | "ino" => b(Badge("C++"), c::CPP),
        "hpp" | "hh" | "hxx" | "h++" => b(Badge("H++"), c::CPP),
        "cs" | "csx" => b(Badge("C#"), c::CS),
        "zig" => b(Badge("ZIG"), c::ZIG),
        "nim" => b(Badge("NIM"), 0xffc200),
        "v" => b(Badge("V"), 0x5d87bf),
        "d" => b(Badge("D"), 0xba595e),
        "asm" | "s" | "nasm" => b(Badge("ASM"), c::ASM),
        "m" | "mm" => b(Badge("OC"), 0x438eff),
        "f" | "f90" | "f95" | "for" => b(Badge("F"), 0x4d41b1),
        "cu" | "cuh" => b(Badge("CU"), 0x76b900),
        // JVM, .NET
        "java" | "class" | "jar" => b(Badge("JV"), c::JAVA),
        "kt" | "kts" => b(Badge("KT"), c::KOTLIN),
        "scala" | "sc" => b(Badge("SC"), c::SCALA),
        "groovy" | "gradle" => b(Badge("GR"), 0x4298b8),
        "clj" | "cljs" | "cljc" | "edn" => b(Badge("CLJ"), c::CLOJURE),
        "fs" | "fsx" | "fsi" => b(Badge("F#"), 0xb845fc),
        "vb" => b(Badge("VB"), 0x945db7),
        // Scripts
        "py" | "pyw" | "pyi" => b(Badge("PY"), c::PY),
        "ipynb" => b(Badge("NB"), 0xda5b0b),
        "rb" | "erb" | "rake" | "gemspec" => b(Badge("RB"), c::RUBY),
        "php" => b(Badge("PHP"), c::PHP),
        "lua" | "luau" => b(Badge("LUA"), c::LUA),
        "pl" | "pm" => b(Badge("PL"), c::PERL),
        "r" | "rmd" => b(Badge("R"), c::R),
        "jl" => b(Badge("JL"), c::JULIA),
        "dart" => b(Badge("DA"), c::DART),
        "swift" => b(Badge("SW"), c::SWIFT),
        "ex" | "exs" | "heex" | "eex" => b(Badge("EX"), c::ELIXIR),
        "erl" | "hrl" => b(Badge("ERL"), c::ERLANG),
        "hs" | "lhs" => b(Badge("HS"), c::HASKELL),
        "ml" | "mli" => b(Badge("ML"), c::OCAML),
        "elm" => b(Badge("ELM"), 0x60b5cc),
        "sol" => b(Badge("SOL"), c::SOLIDITY),
        "coffee" => b(Badge("CF"), 0x244776),
        "tcl" => b(Badge("TCL"), 0xe4cc98),
        "gd" => b(Badge("GD"), 0x478cbf),
        "glsl" | "vert" | "frag" | "wgsl" | "hlsl" | "shader" => b(Badge("GL"), 0x5686a5),
        "sql" | "psql" | "mysql" => b(Database, c::SQL),
        "prisma" => b(Database, 0x5a67d8),
        "sqlite" | "sqlite3" | "db" | "mdb" | "accdb" => b(Database, c::DB),
        // Shell
        "sh" | "bash" | "zsh" | "fish" | "ksh" | "csh" | "tcsh" | "nu" => b(Terminal, c::SHELL),
        "ps1" | "psm1" | "psd1" => b(Terminal, 0x5391fe),
        "bat" | "cmd" => b(Terminal, 0xc1f12e),
        "awk" | "sed" => b(Terminal, c::SHELL),
        // Données et configuration
        "json" | "jsonc" | "json5" | "jsonl" | "ndjson" | "geojson" => b(Badge("{}"), c::JSON),
        "yaml" | "yml" => b(Badge("YML"), c::YAML),
        "toml" => b(Badge("TML"), c::TOML),
        "xml" | "xsd" | "xsl" | "xslt" | "plist" | "csproj" | "fsproj" | "vbproj" | "sln" | "resx" | "xaml" => b(Badge("XML"), c::XML),
        "ini" | "cfg" | "conf" | "config" | "properties" | "prefs" | "reg" | "desktop" | "service" | "editorconfig" => b(Gear, c::CONFIG),
        "env" => b(Key, c::KEY),
        "csv" | "tsv" | "psv" => b(Table, c::DATA),
        "xls" | "xlsx" | "xlsm" | "ods" | "numbers" => b(Table, c::EXCEL),
        "proto" => b(Badge("PB"), 0x4285f4),
        "tf" | "tfvars" | "hcl" => b(Badge("TF"), 0x7b42bc),
        "nix" => b(Badge("NIX"), c::NIX),
        "dockerfile" => b(Container, c::DOCKER),
        "log" | "out" => b(Text, 0x8b9bab),
        "diff" | "patch" => b(Badge("±"), 0x41b883),
        // Documents
        "md" | "mdx" | "markdown" | "rst" | "adoc" | "asciidoc" | "org" => b(Badge("MD"), c::MD),
        "txt" | "text" | "nfo" => b(Text, c::DOC),
        "pdf" => b(Badge("PDF"), c::PDF),
        "doc" | "docx" | "odt" | "rtf" | "pages" => b(Badge("W"), c::WORD),
        "ppt" | "pptx" | "odp" | "key" => b(Badge("P"), c::PPT),
        "tex" | "sty" | "cls" | "bib" => b(Badge("TEX"), c::TEX),
        "epub" | "mobi" => b(Badge("EPB"), 0x85b500),
        // Médias
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "icns" | "tif" | "tiff" | "avif" | "heic" | "heif" | "svg" | "svgz" | "psd" | "xcf" | "ai" | "sketch" | "fig" | "kra" | "raw" | "cr2" | "nef" | "dng" | "exr" | "hdr" => b(Image, c::IMAGE),
        "mp3" | "wav" | "flac" | "ogg" | "oga" | "opus" | "m4a" | "aac" | "wma" | "aiff" | "aif" | "mid" | "midi" => b(Audio, c::AUDIO),
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "wmv" | "flv" | "m4v" | "mpg" | "mpeg" | "3gp" => b(Video, c::VIDEO),
        "ttf" | "otf" | "woff" | "woff2" | "eot" | "pfb" => b(Badge("Aa"), c::FONT),
        "glb" | "gltf" | "obj" | "fbx" | "stl" | "blend" | "3ds" | "dae" | "ply" => b(Badge("3D"), 0x7a6ff0),
        // Archives et paquets
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "7z" | "rar" | "lz" | "lzma" | "z" | "cab" | "iso" => b(Archive, c::ARCHIVE),
        "deb" | "rpm" | "apk" | "aab" | "msi" | "msix" | "dmg" | "pkg" | "appimage" | "snap" | "flatpak" | "whl" | "crate" | "nupkg" | "vsix" | "xpi" | "crx" => b(Package, 0xa1887f),
        "exe" | "dll" | "so" | "dylib" | "a" | "lib" | "o" | "obj_" | "bin" | "elf" | "pyc" | "pyo" | "wasm_" => b(Badge("01"), c::BIN),
        // Sécurité
        "pem" | "crt" | "cer" | "der" | "p12" | "pfx" | "jks" | "keystore" | "pub" | "asc" | "gpg" | "sig" | "minisig" | "ppk" => b(Key, c::KEY),
        "lock" => b(Lock, c::LOCK),
        _ => return None,
    })
}

/// Fichiers reconnus à leur nom (en minuscules).
fn by_name(name: &str) -> Option<Builtin> {
    use Glyph::*;
    Some(match name {
        ".novaterm.toml" => b(Nova, c::NOVA),
        "dockerfile" | "containerfile" | ".dockerignore" | "docker-compose.yml" | "docker-compose.yaml" | "compose.yml" | "compose.yaml" => b(Container, c::DOCKER),
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitkeep" | ".git-blame-ignore-revs" | ".mailmap" => b(Git, c::GIT),
        "makefile" | "gnumakefile" | "justfile" | "cmakelists.txt" | "meson.build" | "build.ninja" | "rakefile" | "taskfile.yml" | "procfile" | "vagrantfile" => b(Gear, 0x6d8086),
        "package.json" => b(Package, 0xcb3837),
        "cargo.toml" => b(Package, c::RUST),
        "go.mod" | "go.work" => b(Package, c::GO),
        "pyproject.toml" | "setup.py" | "setup.cfg" | "requirements.txt" | "pipfile" => b(Package, c::PY),
        "composer.json" => b(Package, c::PHP),
        "gemfile" => b(Package, c::RUBY),
        "pom.xml" | "build.gradle" | "build.gradle.kts" | "settings.gradle" | "settings.gradle.kts" => b(Package, c::JAVA),
        "pubspec.yaml" => b(Package, c::DART),
        "deno.json" | "deno.jsonc" | "bunfig.toml" => b(Package, 0x9aa5b1),
        "package-lock.json" | "yarn.lock" | "pnpm-lock.yaml" | "bun.lockb" | "bun.lock" | "cargo.lock" | "poetry.lock" | "pipfile.lock" | "gemfile.lock" | "composer.lock" | "go.sum" | "flake.lock" | "uv.lock" | "deno.lock" => b(Lock, c::LOCK),
        "license" | "licence" | "copying" | "license.md" | "license.txt" | "licence.md" | "licence.txt" | "unlicense" | "notice" => b(License, 0xd0b344),
        "readme" | "readme.md" | "readme.txt" | "readme.rst" | "lisezmoi.md" => b(Info, 0x42a5f5),
        "changelog" | "changelog.md" | "changes.md" | "history.md" | "news.md" => b(Text, 0x8bc34a),
        "contributing.md" | "code_of_conduct.md" | "security.md" | "authors" | "authors.md" | "codeowners" | "maintainers" => b(Info, 0x8d9aa5),
        "claude.md" | "agents.md" | "gemini.md" | "copilot-instructions.md" => b(Badge("AI"), 0xd97757),
        "tsconfig.json" | "jsconfig.json" => b(Gear, c::TS),
        ".editorconfig" | ".prettierrc" | ".prettierignore" | ".eslintrc" | ".eslintignore" | ".npmrc" | ".nvmrc" | ".node-version" | ".python-version" | ".ruby-version" | ".tool-versions" | "rust-toolchain" | "rust-toolchain.toml" | "rustfmt.toml" | ".rustfmt.toml" | "clippy.toml" | ".clang-format" | ".babelrc" | ".browserslistrc" | ".stylelintrc" => b(Gear, c::CONFIG),
        ".env" | ".envrc" | ".netrc" | "id_rsa" | "id_ed25519" | "id_ecdsa" | "known_hosts" | "authorized_keys" => b(Key, c::KEY),
        _ => {
            if name.starts_with(".env.") {
                return Some(b(Key, c::KEY));
            }
            if name.starts_with("readme") {
                return Some(b(Info, 0x42a5f5));
            }
            if name.starts_with("license") || name.starts_with("licence") {
                return Some(b(License, 0xd0b344));
            }
            if name.starts_with("dockerfile") || name.ends_with(".dockerfile") {
                return Some(b(Container, c::DOCKER));
            }
            if name.starts_with(".eslintrc") || name.starts_with(".prettierrc") || name.starts_with("vite.config") || name.starts_with("webpack.config") || name.starts_with("tailwind.config") || name.starts_with("next.config") || name.starts_with("svelte.config") || name.starts_with("vitest.config") || name.starts_with("jest.config") || name.starts_with("babel.config") || name.starts_with("rollup.config") || name.starts_with("postcss.config") || name.starts_with("astro.config") || name.starts_with("nuxt.config") {
                return Some(b(Gear, 0x8dc149));
            }
            return None;
        }
    })
}

/// Couleur des dossiers selon leur rôle (en minuscules).
fn folder_color(name: &str) -> Option<u32> {
    Some(match name {
        "src" | "source" | "sources" | "lib" | "libs" | "app" | "apps" | "core" | "crates" | "packages" | "pkg" | "internal" | "cmd" => 0x4f8fdc,
        "test" | "tests" | "__tests__" | "spec" | "specs" | "e2e" | "fixtures" | "__mocks__" | "testdata" | "benches" | "bench" => 0x5fae5f,
        "doc" | "docs" | "documentation" | "wiki" | "man" => 0x29a3c7,
        "assets" | "static" | "public" | "images" | "image" | "img" | "icons" | "media" | "resources" | "res" | "fonts" | "sounds" | "audio" | "videos" | "screenshots" => 0xa86bd1,
        "build" | "dist" | "out" | "target" | "bin" | "obj" | "release" | "debug" | ".next" | ".nuxt" | "coverage" | ".cache" | "tmp" | "temp" => 0x8a8f98,
        "node_modules" | "vendor" | ".venv" | "venv" | "env" | "__pycache__" | "bower_components" | "third_party" | "deps" | ".yarn" | ".pnpm-store" => 0x6f8f72,
        ".git" | ".svn" | ".hg" => 0xf05032,
        ".github" | ".gitlab" | ".circleci" | ".husky" | ".devcontainer" | "ci" | ".ci" => 0x5b7bd5,
        ".vscode" | ".idea" | ".zed" | ".fleet" | ".claude" | ".cursor" => 0x3a8ee6,
        "config" | "configs" | ".config" | "conf" | "settings" | "etc" => 0xc9a227,
        "scripts" | "script" | "tools" | "tooling" | "utils" | "util" | "helpers" | "hooks" => 0x2bb3a0,
        "components" | "ui" | "views" | "pages" | "layouts" | "widgets" | "screens" | "templates" | "routes" => 0x26a69a,
        "styles" | "css" | "scss" | "sass" | "theme" | "themes" => 0xe06c9f,
        "api" | "server" | "backend" | "services" | "service" | "controllers" | "handlers" | "middleware" => 0xe5734a,
        "db" | "database" | "migrations" | "models" | "schema" | "schemas" | "prisma" | "data" | "seeds" => 0xe0a23a,
        "i18n" | "locales" | "locale" | "lang" | "langs" | "translations" => 0x37b5c9,
        "packaging" | "deploy" | "deployment" | "docker" | "k8s" | "kubernetes" | "helm" | "infra" | "terraform" | "ansible" => 0x6c6fd8,
        "examples" | "example" | "samples" | "demo" | "demos" | "playground" => 0xd4b14a,
        "include" | "includes" | "headers" => 0x6e8fb8,
        "secrets" | ".ssh" | "keys" | "certs" | "certificates" => 0xe8b33a,
        _ => return None,
    })
}

/// Icône intégrée d'un fichier ou d'un dossier.
pub fn builtin_for(name: &str, is_dir: bool) -> Builtin {
    let lower = name.to_lowercase();
    if is_dir {
        let color = folder_color(&lower).map(|c| [(c >> 16) as u8, (c >> 8) as u8, c as u8]);
        return Builtin { glyph: Glyph::Folder, color };
    }
    if let Some(bi) = by_name(&lower) {
        return bi;
    }
    // Extensions doubles d'abord (« d.ts »), puis la dernière.
    let mut rest = lower.as_str();
    while let Some(i) = rest.find('.') {
        rest = &rest[i + 1..];
        if rest.is_empty() {
            break;
        }
        if let Some(bi) = by_extension(rest) {
            return bi;
        }
    }
    b(Glyph::Doc, c::DOC)
}

fn col(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn darker(c: Color32, f: f32) -> Color32 {
    Color32::from_rgb((c.r() as f32 * f) as u8, (c.g() as f32 * f) as u8, (c.b() as f32 * f) as u8)
}

/// Texte lisible sur `bg` (noir ou blanc).
fn on(bg: Color32) -> Color32 {
    let l = 0.299 * bg.r() as f32 + 0.587 * bg.g() as f32 + 0.114 * bg.b() as f32;
    if l > 150.0 {
        Color32::from_rgb(28, 30, 36)
    } else {
        Color32::WHITE
    }
}

/// Dessine une icône intégrée dans `rect` (carré ; 16 px conseillés).
/// `accent` : couleur des dossiers ordinaires ; `bg` : fond (pour les découpes).
pub fn paint_builtin(p: &Painter, rect: Rect, icon: Builtin, open: bool, accent: Color32, bg: Color32) {
    let k = rect.width().min(rect.height()) / 16.0;
    let o = rect.center();
    let at = |x: f32, y: f32| Pos2::new(o.x + x * k, o.y + y * k);
    let r = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(at(x0, y0), at(x1, y1));
    let color = icon.color.map(col).unwrap_or(accent);
    let sw = (1.3 * k).max(1.0);
    let stroke = Stroke::new(sw, color);
    match icon.glyph {
        Glyph::Folder => {
            let back = darker(color, 0.78);
            p.rect_filled(r(-7.0, -6.0, -1.5, -3.0), 1.5 * k, back);
            if open {
                p.rect_filled(r(-7.0, -4.5, 7.0, 6.0), 2.0 * k, back);
                p.add(Shape::convex_polygon(vec![at(-5.0, -1.0), at(8.0, -1.0), at(6.0, 6.0), at(-7.0, 6.0)], color, Stroke::NONE));
            } else {
                p.rect_filled(r(-7.0, -4.5, 7.0, 6.0), 2.0 * k, color);
                p.line_segment([at(-6.0, -2.6), at(6.0, -2.6)], Stroke::new(0.8 * k, Color32::from_white_alpha(70)));
            }
        }
        Glyph::Badge(label) => {
            p.rect_filled(r(-7.0, -7.0, 7.0, 7.0), 3.0 * k, color);
            let n = label.chars().count();
            let size = match n {
                1 => 10.5,
                2 => 8.6,
                _ => 6.9,
            } * k;
            p.text(at(0.0, 0.4), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(size), on(color));
        }
        Glyph::Doc | Glyph::Text => {
            let page = vec![at(-5.5, -7.0), at(2.0, -7.0), at(5.5, -3.5), at(5.5, 7.0), at(-5.5, 7.0)];
            p.add(Shape::convex_polygon(page, color.gamma_multiply(0.22), stroke));
            p.add(Shape::convex_polygon(vec![at(2.0, -7.0), at(5.5, -3.5), at(2.0, -3.5)], color, Stroke::NONE));
            if icon.glyph == Glyph::Text {
                for y in [-0.5, 2.0, 4.5] {
                    p.line_segment([at(-3.0, y), at(if y > 4.0 { 1.0 } else { 3.0 }, y)], Stroke::new(1.1 * k, color));
                }
            }
        }
        Glyph::Image => {
            p.rect_filled(r(-7.0, -6.0, 7.0, 6.0), 2.0 * k, color);
            p.circle_filled(at(3.0, -2.5), 1.7 * k, on(color));
            p.add(Shape::convex_polygon(vec![at(-6.0, 5.0), at(-2.0, -1.0), at(2.0, 5.0)], on(color).gamma_multiply(0.9), Stroke::NONE));
            p.add(Shape::convex_polygon(vec![at(0.5, 5.0), at(3.5, 1.0), at(6.0, 5.0)], on(color).gamma_multiply(0.7), Stroke::NONE));
        }
        Glyph::Audio => {
            p.circle_filled(at(-3.0, 4.0), 2.8 * k, color);
            p.line_segment([at(-0.5, 4.0), at(-0.5, -6.5)], Stroke::new(1.6 * k, color));
            p.add(Shape::convex_polygon(vec![at(-0.5, -6.5), at(5.0, -4.5), at(5.0, -2.0), at(-0.5, -4.0)], color, Stroke::NONE));
        }
        Glyph::Video => {
            p.rect_filled(r(-7.0, -5.5, 7.0, 5.5), 2.5 * k, color);
            p.add(Shape::convex_polygon(vec![at(-2.0, -3.0), at(3.5, 0.0), at(-2.0, 3.0)], on(color), Stroke::NONE));
        }
        Glyph::Archive => {
            p.rect_filled(r(-6.0, -7.0, 6.0, 7.0), 2.0 * k, color);
            let z = on(color).gamma_multiply(0.85);
            for (i, y) in [-6.0, -4.0, -2.0, 0.0].into_iter().enumerate() {
                let x = if i % 2 == 0 { -1.6 } else { 0.0 };
                p.rect_filled(r(x, y, x + 1.6, y + 1.4), 0.0, z);
            }
            p.rect_filled(r(-1.8, 1.8, 1.8, 5.0), 0.8 * k, z);
        }
        Glyph::Lock => {
            let arc: Vec<Pos2> = (0..=12).map(|i| {
                let a = std::f32::consts::PI * (i as f32 / 12.0);
                at(-3.6 * a.cos(), -1.0 - 4.4 * a.sin())
            }).collect();
            p.add(Shape::line(arc, Stroke::new(1.7 * k, color)));
            p.rect_filled(r(-6.0, -1.0, 6.0, 7.0), 2.0 * k, color);
            p.circle_filled(at(0.0, 2.6), 1.3 * k, on(color));
        }
        Glyph::Key => {
            p.circle_stroke(at(-3.0, -2.5), 3.3 * k, Stroke::new(1.8 * k, color));
            p.line_segment([at(-0.7, 0.0), at(6.0, 6.5)], Stroke::new(1.8 * k, color));
            p.line_segment([at(3.0, 3.6), at(4.8, 1.8)], Stroke::new(1.6 * k, color));
            p.line_segment([at(5.0, 5.5), at(6.6, 3.9)], Stroke::new(1.6 * k, color));
        }
        Glyph::Database => {
            p.rect_filled(r(-6.0, -4.5, 6.0, 4.5), 0.0, color);
            p.add(Shape::ellipse_filled(at(0.0, 4.5), Vec2::new(6.0, 2.3) * k, color));
            p.add(Shape::ellipse_filled(at(0.0, -4.5), Vec2::new(6.0, 2.3) * k, color));
            let line = on(color).gamma_multiply(0.55);
            p.add(Shape::ellipse_stroke(at(0.0, -4.5), Vec2::new(6.0, 2.3) * k, Stroke::new(0.9 * k, line)));
            for y in [-0.6, 2.6] {
                p.line_segment([at(-6.0, y), at(6.0, y)], Stroke::new(0.8 * k, line));
            }
        }
        Glyph::Gear => {
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                let (s, cs) = a.sin_cos();
                let (w, r0, r1) = (1.6, 4.0, 7.0);
                let pt = |rr: f32, ww: f32| at(cs * rr - s * ww, s * rr + cs * ww);
                p.add(Shape::convex_polygon(vec![pt(r0, -w), pt(r1, -w * 0.8), pt(r1, w * 0.8), pt(r0, w)], color, Stroke::NONE));
            }
            p.circle_filled(at(0.0, 0.0), 5.2 * k, color);
            p.circle_filled(at(0.0, 0.0), 2.1 * k, bg);
        }
        Glyph::Terminal => {
            p.rect_filled(r(-7.0, -6.0, 7.0, 6.0), 2.5 * k, darker(color, 0.55));
            p.rect_stroke(r(-7.0, -6.0, 7.0, 6.0), 2.5 * k, Stroke::new(0.9 * k, color), egui::StrokeKind::Inside);
            let s2 = Stroke::new(1.5 * k, color);
            p.add(Shape::line(vec![at(-4.5, -2.5), at(-1.5, 0.0), at(-4.5, 2.5)], s2));
            p.line_segment([at(0.5, 3.0), at(4.5, 3.0)], s2);
        }
        Glyph::Git => {
            let s2 = Stroke::new(1.6 * k, color);
            p.line_segment([at(-3.5, -5.0), at(-3.5, 5.0)], s2);
            p.add(Shape::line(vec![at(3.5, -2.0), at(3.5, 0.0), at(-3.5, 3.5)], s2));
            for (x, y) in [(-3.5, -5.0), (-3.5, 5.0), (3.5, -3.0)] {
                p.circle_filled(at(x, y), 2.1 * k, color);
            }
        }
        Glyph::Info => {
            p.circle_filled(o, 7.0 * k, color);
            p.circle_filled(at(0.0, -3.4), 1.2 * k, on(color));
            p.rect_filled(r(-1.0, -1.2, 1.0, 4.4), 0.6 * k, on(color));
        }
        Glyph::Table => {
            p.rect_filled(r(-7.0, -6.0, 7.0, 6.0), 1.8 * k, color);
            let l = Stroke::new(0.9 * k, on(color).gamma_multiply(0.8));
            p.line_segment([at(-7.0, -2.0), at(7.0, -2.0)], l);
            p.line_segment([at(-7.0, 2.0), at(7.0, 2.0)], l);
            p.line_segment([at(-2.0, -6.0), at(-2.0, 6.0)], l);
            p.line_segment([at(2.5, -6.0), at(2.5, 6.0)], l);
        }
        Glyph::Package => {
            let top = darker(color, 1.0);
            p.add(Shape::convex_polygon(vec![at(0.0, -7.0), at(6.5, -3.5), at(0.0, 0.0), at(-6.5, -3.5)], top, Stroke::NONE));
            p.add(Shape::convex_polygon(vec![at(-6.5, -3.5), at(0.0, 0.0), at(0.0, 7.5), at(-6.5, 4.0)], darker(color, 0.8), Stroke::NONE));
            p.add(Shape::convex_polygon(vec![at(0.0, 0.0), at(6.5, -3.5), at(6.5, 4.0), at(0.0, 7.5)], darker(color, 0.62), Stroke::NONE));
        }
        Glyph::License => {
            p.add(Shape::convex_polygon(vec![at(-3.5, 2.0), at(-1.0, 2.0), at(-1.0, 7.5), at(-2.3, 6.3), at(-3.5, 7.5)], darker(color, 0.75), Stroke::NONE));
            p.add(Shape::convex_polygon(vec![at(1.0, 2.0), at(3.5, 2.0), at(3.5, 7.5), at(2.3, 6.3), at(1.0, 7.5)], darker(color, 0.75), Stroke::NONE));
            p.circle_filled(at(0.0, -1.5), 5.5 * k, color);
            p.circle_stroke(at(0.0, -1.5), 3.4 * k, Stroke::new(0.9 * k, on(color).gamma_multiply(0.6)));
        }
        Glyph::Container => {
            for (x, y) in [(-5.5, -1.5), (-2.0, -1.5), (1.5, -1.5), (-2.0, -5.0), (1.5, -5.0)] {
                p.rect_filled(r(x, y, x + 3.0, y + 3.0), 0.5 * k, color);
            }
            p.add(Shape::convex_polygon(vec![at(-7.5, 2.2), at(7.0, 2.2), at(5.0, 6.0), at(-5.0, 6.0)], color, Stroke::NONE));
        }
        Glyph::Nova => {
            p.rect_filled(r(-7.0, -7.0, 7.0, 7.0), 3.0 * k, color);
            let s2 = Stroke::new(1.6 * k, on(color));
            p.add(Shape::line(vec![at(-4.5, -3.0), at(-1.0, 0.0), at(-4.5, 3.0)], s2));
            p.line_segment([at(0.5, 3.5), at(4.5, 3.5)], s2);
        }
    }
}

// ---------------------------------------------------------------------------
// Thèmes au format VS Code
// ---------------------------------------------------------------------------

/// Table d'un thème d'icônes (format des thèmes d'icônes de VS Code).
#[derive(Default, Debug)]
pub struct Manifest {
    /// Icône → chemin du fichier, relatif à la racine du thème (vérifié).
    defs: HashMap<String, String>,
    base: Assoc,
    light: Option<Assoc>,
}

#[derive(Default, Debug)]
struct Assoc {
    file: Option<String>,
    folder: Option<String>,
    folder_open: Option<String>,
    exts: HashMap<String, String>,
    names: HashMap<String, String>,
    folders: HashMap<String, String>,
    folders_open: HashMap<String, String>,
    langs: HashMap<String, String>,
}

fn str_map(v: &serde_json::Value, key: &str) -> HashMap<String, String> {
    v.get(key)
        .and_then(|m| m.as_object())
        .map(|m| m.iter().filter_map(|(k, v)| Some((k.to_lowercase(), v.as_str()?.to_string()))).collect())
        .unwrap_or_default()
}

fn assoc(v: &serde_json::Value) -> Assoc {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
    Assoc {
        file: s("file"),
        folder: s("folder"),
        folder_open: s("folderExpanded"),
        exts: str_map(v, "fileExtensions"),
        names: str_map(v, "fileNames"),
        folders: str_map(v, "folderNames"),
        folders_open: str_map(v, "folderNamesExpanded"),
        langs: str_map(v, "languageIds"),
    }
}

/// Chemin `rel` (relatif au dossier `dir` du manifeste) ramené à la racine du thème,
/// ou None s'il en sort, s'il est absolu ou si ce n'est pas une image SVG/PNG.
fn resolve_rel(dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    if rel.starts_with('/') || rel.contains('\\') || rel.contains(':') {
        return None;
    }
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => {
                if !s.chars().all(|c| c.is_ascii_alphanumeric() || "._-+@".contains(c)) {
                    return None;
                }
                parts.push(s);
            }
        }
    }
    let out = parts.join("/");
    let lower = out.to_lowercase();
    (lower.ends_with(".svg") || lower.ends_with(".png")).then_some(out)
}

impl Manifest {
    /// `manifest_rel` : emplacement du manifeste dans le thème (ex. « dist/material-icons.json »).
    pub fn parse(json: &[u8], manifest_rel: &str) -> Result<Manifest, String> {
        let v: serde_json::Value = serde_json::from_slice(json).map_err(|e| format!("manifeste illisible : {e}"))?;
        let dir = manifest_rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        let mut defs = HashMap::new();
        let Some(map) = v.get("iconDefinitions").and_then(|d| d.as_object()) else {
            return Err("ce n'est pas un thème d'icônes (pas de « iconDefinitions »)".into());
        };
        for (id, def) in map {
            // Les thèmes à base de police (« fontCharacter ») ne sont pas pris en charge.
            if let Some(rel) = def.get("iconPath").and_then(|p| p.as_str()).and_then(|p| resolve_rel(dir, p)) {
                defs.insert(id.clone(), rel);
            }
        }
        if defs.is_empty() {
            return Err("aucune icône SVG ou PNG dans ce thème (les thèmes à base de police ne sont pas pris en charge)".into());
        }
        let light = v.get("light").map(assoc);
        Ok(Manifest { defs, base: assoc(&v), light })
    }

    pub fn len(&self) -> usize {
        self.defs.len()
    }

    /// Icône (nom de définition) pour ce fichier ou ce dossier.
    pub fn lookup(&self, name: &str, parent: Option<&str>, is_dir: bool, open: bool, light: bool) -> Option<&str> {
        let lower = name.to_lowercase();
        let layers: Vec<&Assoc> = if light { self.light.iter().chain(std::iter::once(&self.base)).collect() } else { vec![&self.base] };
        let found = |f: &dyn Fn(&Assoc) -> Option<String>| layers.iter().find_map(|a| f(a));
        let id = if is_dir {
            found(&|a| if open { a.folders_open.get(&lower).or(a.folders.get(&lower)).cloned() } else { a.folders.get(&lower).cloned() })
                .or_else(|| found(&|a| if open { a.folder_open.clone().or(a.folder.clone()) } else { a.folder.clone() }))
        } else {
            let with_parent = parent.map(|p| format!("{}/{lower}", p.to_lowercase()));
            found(&|a| with_parent.as_ref().and_then(|wp| a.names.get(wp)).or(a.names.get(&lower)).cloned())
                .or_else(|| {
                    // Extension la plus longue d'abord : « spec.ts », puis « ts ».
                    let mut rest = lower.as_str();
                    while let Some(i) = rest.find('.') {
                        rest = &rest[i + 1..];
                        if rest.is_empty() {
                            break;
                        }
                        if let Some(id) = found(&|a| a.exts.get(rest).cloned()) {
                            return Some(id);
                        }
                    }
                    None
                })
                .or_else(|| language_of(&lower).and_then(|l| found(&|a| a.langs.get(l).cloned())))
                .or_else(|| found(&|a| a.file.clone()))
        }?;
        self.defs.get_key_value(&id).map(|(k, _)| k.as_str())
    }

    fn rel(&self, id: &str) -> Option<&str> {
        self.defs.get(id).map(|s| s.as_str())
    }
}

/// Identifiant de langage VS Code (les extensions que les thèmes associent par langage).
fn language_of(lower: &str) -> Option<&'static str> {
    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or(lower);
    Some(match (lower, ext) {
        ("makefile" | "gnumakefile", _) | (_, "mk" | "mak") => "makefile",
        ("dockerfile" | "containerfile", _) => "dockerfile",
        (_, "rs") => "rust",
        (_, "py") => "python",
        (_, "js" | "mjs" | "cjs") => "javascript",
        (_, "ts" | "mts" | "cts") => "typescript",
        (_, "jsx") => "javascriptreact",
        (_, "tsx") => "typescriptreact",
        (_, "go") => "go",
        (_, "c" | "h") => "c",
        (_, "cpp" | "cc" | "cxx" | "hpp") => "cpp",
        (_, "cs") => "csharp",
        (_, "java") => "java",
        (_, "rb") => "ruby",
        (_, "php") => "php",
        (_, "sh" | "bash" | "zsh") => "shellscript",
        (_, "ps1") => "powershell",
        (_, "bat" | "cmd") => "bat",
        (_, "md") => "markdown",
        (_, "json") => "json",
        (_, "yaml" | "yml") => "yaml",
        (_, "toml") => "toml",
        (_, "xml") => "xml",
        (_, "html" | "htm") => "html",
        (_, "css") => "css",
        (_, "scss") => "scss",
        (_, "sql") => "sql",
        (_, "lua") => "lua",
        (_, "swift") => "swift",
        (_, "txt") => "plaintext",
        (_, "log") => "log",
        (_, "ini" | "cfg") => "ini",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Catalogue, téléchargement et cache
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub license: String,
    /// Racine du thème (URL absolue, se terminant par « / »).
    pub url: String,
    /// Manifeste, relatif à la racine.
    pub manifest: String,
}

fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Adresse acceptée : HTTPS, ou HTTP vers cette machine (essais locaux).
fn allowed_url(u: &str) -> bool {
    u.starts_with("https://") || u.starts_with("http://127.0.0.1") || u.starts_with("http://localhost")
}

/// `rel` relatif à l'adresse `base` (dossier de `base` si ce n'est pas un dossier).
fn join_url(base: &str, rel: &str) -> String {
    if rel.starts_with("https://") || rel.starts_with("http://") {
        return rel.to_string();
    }
    let dir = match base.rfind('/') {
        Some(i) => &base[..=i],
        None => base,
    };
    format!("{dir}{}", rel.trim_start_matches("./"))
}

pub fn parse_catalog(json: &[u8], index_url: &str) -> Result<Vec<CatalogEntry>, String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|e| format!("catalogue illisible : {e}"))?;
    let list = v.get("themes").and_then(|t| t.as_array()).ok_or("catalogue sans « themes »")?;
    let s = |e: &serde_json::Value, k: &str| e.get(k).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let mut out = Vec::new();
    for e in list {
        let id = s(e, "id");
        let mut url = join_url(index_url, &s(e, "url"));
        if !url.ends_with('/') {
            url.push('/');
        }
        let manifest = s(e, "manifest");
        if !safe_id(&id) || !allowed_url(&url) || resolve_rel("", &manifest.replace(".json", ".svg")).is_none() || !manifest.ends_with(".json") {
            continue;
        }
        out.push(CatalogEntry { name: if s(e, "name").is_empty() { id.clone() } else { s(e, "name") }, id, description: s(e, "description"), author: s(e, "author"), license: s(e, "license"), url, manifest });
    }
    Ok(out)
}

fn cache_root() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("novaterm").join("icon-themes"))
}

/// Dossier des thèmes posés à la main : `<config>/novaterm/icon-themes/<id>/`.
pub fn local_root() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("novaterm").join("icon-themes"))
}

/// Thèmes locaux : (id, nom affiché).
pub fn local_themes() -> Vec<(String, String)> {
    let Some(root) = local_root() else { return Vec::new() };
    let Ok(rd) = std::fs::read_dir(root) else { return Vec::new() };
    let mut v: Vec<(String, String)> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().to_string();
            (safe_id(&id) && find_local_manifest(&e.path()).is_some()).then(|| (id.clone(), id))
        })
        .collect();
    v.sort();
    v
}

/// Manifeste d'un thème local : `icon-theme.json`, sinon le premier `.json` à la
/// racine ou dans `dist/` qui ressemble à un thème d'icônes.
fn find_local_manifest(dir: &Path) -> Option<String> {
    for cand in ["icon-theme.json", "theme.json"] {
        if dir.join(cand).is_file() {
            return Some(cand.into());
        }
    }
    for sub in ["", "dist", "themes"] {
        let d = if sub.is_empty() { dir.to_path_buf() } else { dir.join(sub) };
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.ends_with(".json") && n != "package.json").collect();
        names.sort();
        for n in names {
            let bytes = std::fs::read(d.join(&n)).ok()?;
            if bytes.len() < 8 << 20 && String::from_utf8_lossy(&bytes[..bytes.len().min(65536)]).contains("iconDefinitions") {
                return Some(if sub.is_empty() { n } else { format!("{sub}/{n}") });
            }
        }
    }
    None
}

fn fetch(url: &str, max: usize) -> Result<Vec<u8>, String> {
    if !allowed_url(url) {
        return Err("adresse refusée (HTTPS seulement)".into());
    }
    let mut cmd = std::process::Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    cmd.args(["-fsSL", "--proto", "=http,https", "--proto-redir", "=https", "--max-time", "20", "--max-filesize", &max.to_string(), "-H", &format!("User-Agent: NovaTerm/{}", env!("CARGO_PKG_VERSION")), url]);
    cmd.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|_| "curl est introuvable".to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() { "téléchargement impossible".into() } else { err });
    }
    if out.stdout.len() > max {
        return Err("fichier trop gros".into());
    }
    Ok(out.stdout)
}

/// Écriture atomique (fichier temporaire puis renommage).
fn write_atomic(path: &Path, bytes: &[u8]) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// Image d'une icône (SVG ou PNG), en `px`×`px`.
pub fn rasterize(bytes: &[u8], px: u32) -> Result<egui::ColorImage, String> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_lowercase();
    if head.contains("<svg") || head.contains("<?xml") {
        // Aucun fichier du disque (seulement les images « data: ») : voir images::svg_parse.
        let tree = crate::images::svg_parse(bytes).map_err(|e| e.to_string())?;
        let size = tree.size();
        let scale = px as f32 / size.width().max(size.height()).max(1.0);
        let mut pixmap = resvg::tiny_skia::Pixmap::new(px, px).ok_or("taille invalide")?;
        let dx = (px as f32 - size.width() * scale) / 2.0;
        let dy = (px as f32 - size.height() * scale) / 2.0;
        resvg::render(&tree, resvg::tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, dx, dy), &mut pixmap.as_mut());
        Ok(egui::ColorImage::from_rgba_premultiplied([px as usize, px as usize], pixmap.data()))
    } else {
        let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
        let img = img.resize(px, px, image::imageops::FilterType::Lanczos3).to_rgba8();
        Ok(egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw()))
    }
}

/// Où trouver les fichiers d'un thème.
#[derive(Clone, Debug)]
enum Root {
    Local(PathBuf),
    /// Adresse de la racine, dossier de cache.
    Remote(String, PathBuf),
}

impl Root {
    fn read(&self, rel: &str, max: usize) -> Result<Vec<u8>, String> {
        match self {
            Root::Local(dir) => {
                let p = dir.join(rel);
                let len = std::fs::metadata(&p).map_err(|e| e.to_string())?.len() as usize;
                if len > max {
                    return Err("fichier trop gros".into());
                }
                std::fs::read(p).map_err(|e| e.to_string())
            }
            Root::Remote(url, cache) => {
                let p = cache.join(rel);
                if let Ok(b) = std::fs::read(&p) {
                    return Ok(b);
                }
                let bytes = fetch(&format!("{url}{rel}"), max)?;
                write_atomic(&p, &bytes);
                Ok(bytes)
            }
        }
    }
}

enum Job {
    Catalog(String),
    /// id du thème, entrée du catalogue s'il faut la télécharger.
    Theme(String, Option<CatalogEntry>),
    Icon(u64, String, Root, String),
}

enum Done {
    Catalog(Result<Vec<CatalogEntry>, String>),
    Theme(String, Result<(Arc<Manifest>, Root), String>),
    Icon(u64, String, Result<egui::ColorImage, String>),
}

const ICON_PX: u32 = 64;
const MAX_MANIFEST: usize = 8 << 20;
const MAX_ICON: usize = 512 << 10;

fn run_job(job: Job) -> Done {
    match job {
        Job::Catalog(url) => {
            let cached = cache_root().map(|r| r.join("index.json"));
            let res = fetch(&url, 512 << 10).and_then(|b| {
                let list = parse_catalog(&b, &url)?;
                if let Some(c) = &cached {
                    write_atomic(c, &b);
                }
                Ok(list)
            });
            // Hors ligne : le dernier catalogue connu.
            let res = res.or_else(|e| cached.and_then(|c| std::fs::read(c).ok()).and_then(|b| parse_catalog(&b, &url).ok()).ok_or(e));
            Done::Catalog(res)
        }
        Job::Theme(id, entry) => {
            let res = (|| {
                if let Some(dir) = local_root().map(|r| r.join(&id)).filter(|d| d.is_dir()) {
                    let rel = find_local_manifest(&dir).ok_or("aucun manifeste (.json) dans ce dossier")?;
                    let root = Root::Local(dir);
                    let m = Manifest::parse(&root.read(&rel, MAX_MANIFEST)?, &rel)?;
                    return Ok((Arc::new(m), root));
                }
                let cache = cache_root().ok_or("pas de dossier de cache")?.join(&id);
                let src_file = cache.join("source.json");
                // Source : l'entrée du catalogue, ou celle retenue au premier téléchargement.
                let (url, manifest) = match &entry {
                    Some(e) => (e.url.clone(), e.manifest.clone()),
                    None => {
                        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&src_file).map_err(|_| "thème pas encore téléchargé")?).map_err(|e| e.to_string())?;
                        (v["url"].as_str().unwrap_or("").to_string(), v["manifest"].as_str().unwrap_or("").to_string())
                    }
                };
                if !allowed_url(&url) || !manifest.ends_with(".json") || manifest.contains("..") {
                    return Err("source du thème invalide".into());
                }
                let root = Root::Remote(url.clone(), cache.clone());
                let m = Manifest::parse(&root.read(&manifest, MAX_MANIFEST)?, &manifest)?;
                write_atomic(&src_file, serde_json::json!({ "url": url, "manifest": manifest }).to_string().as_bytes());
                Ok((Arc::new(m), root))
            })();
            Done::Theme(id, res)
        }
        Job::Icon(gen, id, root, rel) => Done::Icon(gen, id, root.read(&rel, MAX_ICON).and_then(|b| rasterize(&b, ICON_PX))),
    }
}

enum ThemeState {
    Off,
    Loading,
    Ready(Arc<Manifest>, Root),
    Failed(String),
}

pub enum CatalogState {
    Idle,
    Loading,
    Ready(Vec<CatalogEntry>),
    Failed(String),
}

/// Thème local : (id, nom affiché).
pub type LocalTheme = (String, String);

/// Icônes du mode développeur : thème choisi, cache des images, travail en arrière-plan.
pub struct IconStore {
    ctx: egui::Context,
    /// Valeur du réglage pour laquelle le thème est chargé.
    mode: String,
    catalog_url: String,
    theme: ThemeState,
    pub catalog: CatalogState,
    /// Thème dont on attend l'entrée du catalogue pour le télécharger.
    want_from_catalog: Option<String>,
    /// Génération : les icônes d'un ancien thème sont ignorées.
    gen: u64,
    textures: RefCell<HashMap<String, Option<egui::TextureHandle>>>,
    pending: RefCell<HashSet<String>>,
    jobs: Option<Sender<Job>>,
    done_tx: Sender<Done>,
    done_rx: Receiver<Done>,
    pub light: bool,
    size_cache: std::cell::Cell<(Option<std::time::Instant>, u64)>,
    local_cache: RefCell<(Option<std::time::Instant>, Vec<LocalTheme>)>,
}

impl IconStore {
    pub fn new(ctx: egui::Context) -> IconStore {
        let (done_tx, done_rx) = channel();
        IconStore { ctx, mode: String::new(), catalog_url: String::new(), theme: ThemeState::Off, catalog: CatalogState::Idle, want_from_catalog: None, gen: 0, textures: RefCell::default(), pending: RefCell::default(), jobs: None, done_tx, done_rx, light: false, size_cache: Default::default(), local_cache: Default::default() }
    }

    fn send(&mut self, job: Job) {
        if self.jobs.is_none() {
            // Quatre ouvriers : les premières icônes d'un dossier arrivent vite.
            let (tx, rx) = channel::<Job>();
            let rx = Arc::new(Mutex::new(rx));
            for _ in 0..4 {
                let (rx, done, ctx) = (rx.clone(), self.done_tx.clone(), self.ctx.clone());
                std::thread::spawn(move || loop {
                    let Ok(job) = rx.lock().map_err(|_| ()).and_then(|r| r.recv().map_err(|_| ())) else { return };
                    if done.send(run_job(job)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                });
            }
            self.jobs = Some(tx);
        }
        if let Some(tx) = &self.jobs {
            let _ = tx.send(job);
        }
    }

    /// Réglages courants (à chaque image : ne fait quelque chose que s'ils changent).
    pub fn sync(&mut self, mode: &str, catalog_url: &str, light: bool) {
        self.light = light;
        let url = if catalog_url.trim().is_empty() { DEFAULT_CATALOG } else { catalog_url.trim() };
        if url != self.catalog_url {
            self.catalog_url = url.to_string();
            self.catalog = CatalogState::Idle;
        }
        if mode != self.mode {
            self.mode = mode.to_string();
            self.reset_theme();
            if !matches!(mode, "builtin" | "simple" | "") && safe_id(mode) {
                self.theme = ThemeState::Loading;
                self.send(Job::Theme(mode.to_string(), None));
            }
        }
        self.poll();
    }

    fn reset_theme(&mut self) {
        self.gen += 1;
        self.theme = ThemeState::Off;
        self.want_from_catalog = None;
        self.textures.borrow_mut().clear();
        self.pending.borrow_mut().clear();
    }

    fn poll(&mut self) {
        while let Ok(d) = self.done_rx.try_recv() {
            match d {
                Done::Catalog(res) => {
                    self.catalog = match res {
                        Ok(v) => CatalogState::Ready(v),
                        Err(e) => CatalogState::Failed(e),
                    };
                    // Thème choisi mais jamais téléchargé : on le récupère maintenant.
                    if let Some(id) = self.want_from_catalog.take().filter(|id| *id == self.mode) {
                        let found = match &self.catalog {
                            CatalogState::Ready(list) => Ok(list.iter().find(|e| e.id == id).cloned()),
                            CatalogState::Failed(e) => Err(e.clone()),
                            _ => Ok(None),
                        };
                        match found {
                            Ok(Some(e)) => {
                                self.theme = ThemeState::Loading;
                                self.send(Job::Theme(id, Some(e)));
                            }
                            Ok(None) => self.theme = ThemeState::Failed(crate::i18n::tf("« {} » n'est pas dans le catalogue", &[&id])),
                            Err(e) => self.theme = ThemeState::Failed(e),
                        }
                    }
                }
                Done::Theme(id, res) => {
                    if id != self.mode {
                        continue;
                    }
                    match res {
                        Ok((m, root)) => self.theme = ThemeState::Ready(m, root),
                        Err(e) if e == "thème pas encore téléchargé" => {
                            self.want_from_catalog = Some(id);
                            self.theme = ThemeState::Loading;
                            self.refresh_catalog();
                        }
                        Err(e) => self.theme = ThemeState::Failed(e),
                    }
                }
                Done::Icon(gen, id, res) => {
                    if gen != self.gen {
                        continue;
                    }
                    self.pending.borrow_mut().remove(&id);
                    let tex = res.ok().map(|img| self.ctx.load_texture(format!("file-icon/{gen}/{id}"), img, egui::TextureOptions::LINEAR));
                    self.textures.borrow_mut().insert(id, tex);
                }
            }
        }
    }

    pub fn refresh_catalog(&mut self) {
        if matches!(self.catalog, CatalogState::Loading) {
            return;
        }
        self.catalog = CatalogState::Loading;
        let url = self.catalog_url.clone();
        self.send(Job::Catalog(url));
    }

    /// Efface les icônes téléchargées (elles reviendront à la demande).
    pub fn clear_cache(&mut self) {
        if let Some(r) = cache_root() {
            let _ = std::fs::remove_dir_all(r);
        }
        let mode = std::mem::take(&mut self.mode);
        self.reset_theme();
        self.sync(&mode, &self.catalog_url.clone(), self.light);
    }

    /// État lisible du thème choisi.
    pub fn status(&self) -> String {
        match &self.theme {
            ThemeState::Off => String::new(),
            ThemeState::Loading => crate::i18n::t("Chargement du thème…").into(),
            ThemeState::Ready(m, root) => {
                let got = self.textures.borrow().values().filter(|t| t.is_some()).count();
                let place = if matches!(root, Root::Local(_)) { crate::i18n::t("dossier local") } else { crate::i18n::t("téléchargé à la demande") };
                crate::i18n::tf("{} icônes disponibles · {} affichées · {}", &[&m.len(), &got, &place])
            }
            ThemeState::Failed(e) => crate::i18n::tf("Thème indisponible : {} (icônes intégrées utilisées)", &[e]),
        }
    }

    /// Taille du cache sur le disque (octets), recalculée au plus toutes les 3 s.
    pub fn cache_size(&self) -> u64 {
        fn walk(p: &Path) -> u64 {
            std::fs::read_dir(p).map(|rd| rd.flatten().map(|e| if e.path().is_dir() { walk(&e.path()) } else { e.metadata().map(|m| m.len()).unwrap_or(0) }).sum()).unwrap_or(0)
        }
        let (at, size) = self.size_cache.get();
        if at.is_some_and(|t| t.elapsed().as_secs() < 3) {
            return size;
        }
        let size = cache_root().map(|r| walk(&r)).unwrap_or(0);
        self.size_cache.set((Some(std::time::Instant::now()), size));
        size
    }

    /// Thèmes locaux, relus au plus toutes les 3 s (leur détection lit les manifestes).
    pub fn local_themes(&self) -> Vec<(String, String)> {
        let mut c = self.local_cache.borrow_mut();
        if c.0.is_none_or(|t| t.elapsed().as_secs() >= 3) {
            *c = (Some(std::time::Instant::now()), local_themes());
        }
        c.1.clone()
    }

    /// Texture du thème pour un nom (aperçu des réglages).
    pub fn texture_for(&self, name: &str, is_dir: bool) -> Option<egui::TextureId> {
        if matches!(self.mode.as_str(), "builtin" | "simple") {
            return None;
        }
        self.texture(name, None, is_dir, false)
    }

    /// Texture du thème pour ce fichier (demandée en arrière-plan si besoin).
    fn texture(&self, name: &str, parent: Option<&str>, is_dir: bool, open: bool) -> Option<egui::TextureId> {
        let ThemeState::Ready(m, root) = &self.theme else { return None };
        let id = m.lookup(name, parent, is_dir, open, self.light)?;
        if let Some(t) = self.textures.borrow().get(id) {
            return t.as_ref().map(|t| t.id());
        }
        if self.pending.borrow_mut().insert(id.to_string()) {
            if let (Some(tx), Some(rel)) = (&self.jobs, m.rel(id)) {
                let _ = tx.send(Job::Icon(self.gen, id.to_string(), root.clone(), rel.to_string()));
            }
        }
        None
    }

    /// Icône d'un fichier (chemin relatif « a/b.rs ») dans une ligne de widgets.
    pub fn ui_icon(&self, ui: &mut egui::Ui, path: &str, accent: Color32, fg: Color32, bg: Color32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
        let mut parts = path.rsplit('/');
        let name = parts.next().unwrap_or(path);
        self.paint(ui.painter(), rect, name, parts.next(), false, false, accent, fg, bg);
    }

    /// Dessine l'icône d'un fichier ou d'un dossier dans `rect`.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, p: &Painter, rect: Rect, name: &str, parent: Option<&str>, is_dir: bool, open: bool, accent: Color32, fg: Color32, bg: Color32) {
        if self.mode == "simple" {
            paint_simple(p, rect.center(), is_dir, fg.gamma_multiply(0.55));
            return;
        }
        if let Some(tex) = self.texture(name, parent, is_dir, open) {
            p.image(tex, rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            return;
        }
        paint_builtin(p, rect, builtin_for(name, is_dir), open, accent, bg);
    }
}

/// Contours monochromes (réglage « simple »).
pub fn paint_simple(painter: &Painter, c: Pos2, is_dir: bool, color: Color32) {
    let stroke = Stroke::new(1.1_f32, color);
    if is_dir {
        let body = Rect::from_center_size(c + Vec2::new(0.0, 1.0), Vec2::new(13.0, 9.0));
        let tab = Rect::from_min_size(body.left_top() - Vec2::new(0.0, 2.0), Vec2::new(5.5, 2.5));
        painter.rect_filled(tab, 1.0, color);
        painter.rect_stroke(body, 1.5, stroke, egui::StrokeKind::Inside);
    } else {
        let r = Rect::from_center_size(c, Vec2::new(9.0, 12.0));
        let fold = 3.0;
        let pts = vec![r.left_top(), Pos2::new(r.right() - fold, r.top()), Pos2::new(r.right(), r.top() + fold), r.right_bottom(), r.left_bottom(), r.left_top()];
        painter.add(Shape::line(pts, stroke));
        painter.line_segment([Pos2::new(r.right() - fold, r.top()), Pos2::new(r.right() - fold, r.top() + fold)], stroke);
        painter.line_segment([Pos2::new(r.right() - fold, r.top() + fold), Pos2::new(r.right(), r.top() + fold)], stroke);
    }
}

/// Exemples montrés dans les réglages.
pub const SAMPLES: &[(&str, bool)] = &[
    ("src", true),
    ("tests", true),
    ("node_modules", true),
    (".github", true),
    ("main.rs", false),
    ("app.tsx", false),
    ("index.js", false),
    ("script.py", false),
    ("README.md", false),
    ("Cargo.toml", false),
    ("package.json", false),
    ("Dockerfile", false),
    (".gitignore", false),
    (".env", false),
    ("logo.png", false),
    ("data.csv", false),
    ("style.css", false),
    ("deploy.sh", false),
    ("archive.zip", false),
    ("yarn.lock", false),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_mapping() {
        assert_eq!(builtin_for("main.rs", false).glyph, Glyph::Badge("RS"));
        assert_eq!(builtin_for("types.d.ts", false).glyph, Glyph::Badge("DTS"));
        assert_eq!(builtin_for("Dockerfile", false).glyph, Glyph::Container);
        assert_eq!(builtin_for(".env.local", false).glyph, Glyph::Key);
        assert_eq!(builtin_for("Cargo.lock", false).glyph, Glyph::Lock);
        assert_eq!(builtin_for("photo.JPG", false).glyph, Glyph::Image);
        assert_eq!(builtin_for("inconnu.qqq", false).glyph, Glyph::Doc);
        assert_eq!(builtin_for("src", true).glyph, Glyph::Folder);
        assert!(builtin_for("src", true).color.is_some() && builtin_for("divers", true).color.is_none());
    }

    #[test]
    fn manifest_lookup_and_paths() {
        let json = br#"{
          "iconDefinitions": {
            "file": {"iconPath": "./../icons/file.svg"},
            "folder": {"iconPath": "./../icons/folder.svg"},
            "folder-open": {"iconPath": "./../icons/folder-open.svg"},
            "folder-src": {"iconPath": "./../icons/folder-src.svg"},
            "rust": {"iconPath": "./../icons/rust.svg"},
            "test-ts": {"iconPath": "./../icons/test-ts.svg"},
            "docker": {"iconPath": "./../icons/docker.svg"},
            "evil": {"iconPath": "../../../etc/passwd.svg"},
            "font": {"fontCharacter": "\\E001"},
            "toml": {"iconPath": "./../icons/toml.svg"},
            "toml_light": {"iconPath": "./../icons/toml_light.svg"}
          },
          "file": "file", "folder": "folder", "folderExpanded": "folder-open",
          "folderNames": {"src": "folder-src"},
          "fileExtensions": {"rs": "rust", "spec.ts": "test-ts", "toml": "toml"},
          "fileNames": {"dockerfile": "docker"},
          "languageIds": {"makefile": "rust"},
          "light": {"fileExtensions": {"toml": "toml_light"}}
        }"#;
        let m = Manifest::parse(json, "dist/material-icons.json").unwrap();
        assert_eq!(m.rel("rust"), Some("icons/rust.svg"));
        assert!(m.rel("evil").is_none() && m.rel("font").is_none());
        assert_eq!(m.lookup("main.RS", None, false, false, false), Some("rust"));
        assert_eq!(m.lookup("a.spec.ts", None, false, false, false), Some("test-ts"));
        assert_eq!(m.lookup("Dockerfile", None, false, false, false), Some("docker"));
        assert_eq!(m.lookup("Makefile", None, false, false, false), Some("rust"));
        assert_eq!(m.lookup("x.unknown", None, false, false, false), Some("file"));
        assert_eq!(m.lookup("src", None, true, false, false), Some("folder-src"));
        assert_eq!(m.lookup("src", None, true, true, false), Some("folder-src"));
        assert_eq!(m.lookup("autre", None, true, true, false), Some("folder-open"));
        assert_eq!(m.lookup("Cargo.toml", None, false, false, true), Some("toml_light"));
        assert_eq!(m.lookup("Cargo.toml", None, false, false, false), Some("toml"));
        assert!(resolve_rel("", "/etc/x.svg").is_none() && resolve_rel("a", "../../x.svg").is_none() && resolve_rel("", "x.exe").is_none());
    }

    #[test]
    fn catalog() {
        let json = br#"{"themes":[
          {"id":"material","name":"Material","url":"material/","manifest":"dist/material-icons.json"},
          {"id":"bad id","url":"x/","manifest":"m.json"},
          {"id":"insecure","url":"http://example.com/t/","manifest":"m.json"},
          {"id":"escape","url":"t/","manifest":"../m.json"}
        ]}"#;
        let v = parse_catalog(json, "https://raw.githubusercontent.com/o/r/main/icon-themes/index.json").unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].url, "https://raw.githubusercontent.com/o/r/main/icon-themes/material/");
    }

    #[test]
    fn svg_without_external_files() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 16 16"><rect width="16" height="16" fill="#f00"/><image href="/etc/hostname" width="16" height="16"/></svg>"##;
        let img = rasterize(svg, 32).unwrap();
        assert_eq!(img.size, [32, 32]);
        assert_eq!(img.pixels[32 * 16 + 16], Color32::from_rgb(255, 0, 0));
    }
}
