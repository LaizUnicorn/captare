//! Directory indexer: render a folder tree as HTML, text, JSON or XML.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexFormat {
    Html,
    Text,
    Json,
    Xml,
}

impl IndexFormat {
    pub fn extension(self) -> &'static str {
        match self {
            IndexFormat::Html => "html",
            IndexFormat::Text => "txt",
            IndexFormat::Json => "json",
            IndexFormat::Xml => "xml",
        }
    }
}

#[derive(Clone, Debug)]
pub struct IndexOptions {
    pub format: IndexFormat,
    pub max_depth: u32,
    pub include_hidden: bool,
    pub include_files: bool,
    pub show_sizes: bool,
    pub follow_symlinks: bool,
    /// Name the folder by its whole path.
    pub full_path: bool,
    /// Text: indent with spaces instead of drawing lines.
    pub plain: bool,
    /// JSON on one line.
    pub compact: bool,
    /// HTML: used instead of the built-in style.
    pub css: Option<String>,
    /// A line at the end (HTML and text).
    pub footer: Option<String>,
    /// Stops the walk with an error once set.
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for IndexOptions {
    fn default() -> Self {
        Self {
            format: IndexFormat::Html,
            max_depth: 0,
            include_hidden: false,
            include_files: true,
            show_sizes: true,
            follow_symlinks: false,
            full_path: false,
            plain: false,
            compact: false,
            css: None,
            footer: None,
            cancel: None,
        }
    }
}

/// Hard cap so a huge tree cannot exhaust memory.
const MAX_ENTRIES: usize = 500_000;

#[derive(Debug, Serialize)]
pub struct Node {
    pub name: String,
    pub is_dir: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Node>,
    #[serde(skip)]
    pub file_count: u64,
    #[serde(skip)]
    pub dir_count: u64,
}

struct Walker<'a> {
    opts: &'a IndexOptions,
    visited: HashSet<PathBuf>,
    count: usize,
}

impl Walker<'_> {
    fn walk(&mut self, path: &Path, name: String, depth: u32) -> Result<Node> {
        let mut node = Node { name, is_dir: true, size: Some(0), children: Vec::new(), file_count: 0, dir_count: 0 };
        if let Ok(c) = path.canonicalize()
            && !self.visited.insert(c)
        {
            node.name.push_str(" (symlink loop)");
            log::debug!("{} was listed already; not going into it again", path.display());
            return Ok(node);
        }
        if self.opts.max_depth != 0 && depth >= self.opts.max_depth {
            return Ok(node);
        }
        let mut entries: Vec<_> = match std::fs::read_dir(path) {
            Ok(rd) => rd.filter_map(|e| e.ok()).collect(),
            Err(e) => {
                log::warn!("cannot read {}: {e}", path.display());
                return Ok(node);
            }
        };
        entries.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        let mut total = 0u64;
        for e in entries {
            if self.opts.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                bail!("cancelled");
            }
            self.count += 1;
            if self.count > MAX_ENTRIES {
                bail!("directory tree has more than {MAX_ENTRIES} entries");
            }
            let fname = e.file_name().to_string_lossy().into_owned();
            if !self.opts.include_hidden && (fname.starts_with('.') || hidden_by_attribute(&e)) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            let p = e.path();
            let (is_dir, len) = if ft.is_symlink() {
                if !self.opts.follow_symlinks {
                    // Listed as a file entry but never traversed.
                    (false, None)
                } else {
                    match std::fs::metadata(&p) {
                        Ok(m) => (m.is_dir(), Some(m.len())),
                        Err(_) => (false, None),
                    }
                }
            } else {
                (ft.is_dir(), e.metadata().ok().map(|m| m.len()))
            };
            if is_dir {
                let child = self.walk(&p, fname, depth + 1)?;
                total += child.size.unwrap_or(0);
                node.file_count += child.file_count;
                node.dir_count += child.dir_count + 1;
                dirs.push(child);
            } else {
                let size = len.unwrap_or(0);
                total += size;
                node.file_count += 1;
                if self.opts.include_files {
                    files.push(Node { name: fname, is_dir: false, size: len, children: Vec::new(), file_count: 0, dir_count: 0 });
                }
            }
        }
        node.size = Some(total);
        node.children = dirs;
        node.children.extend(files);
        Ok(node)
    }
}

/// Whether Windows marks the entry Hidden or System (always false elsewhere).
#[cfg(windows)]
pub fn hidden_by_attribute(e: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
    e.metadata().map(|m| m.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0).unwrap_or(false)
}

#[cfg(not(windows))]
pub fn hidden_by_attribute(_: &std::fs::DirEntry) -> bool {
    false
}

pub fn build_tree(root: &Path, opts: &IndexOptions) -> Result<Node> {
    let meta = std::fs::metadata(root).with_context(|| format!("cannot access {}", root.display()))?;
    if !meta.is_dir() {
        bail!("{} is not a directory", root.display());
    }
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.display().to_string());
    let mut w = Walker { opts, visited: HashSet::new(), count: 0 };
    w.walk(root, name, 0)
}

pub fn index(root: &Path, opts: &IndexOptions) -> Result<String> {
    let start = std::time::Instant::now();
    let mut tree = build_tree(root, opts)?;
    log::debug!("indexed {} as {:?}: {} files, {} folders ({} ms)", root.display(), opts.format, tree.file_count, tree.dir_count, start.elapsed().as_millis());
    if !opts.show_sizes {
        strip_sizes(&mut tree);
    }
    if opts.full_path {
        tree.name = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf()).display().to_string();
    }
    Ok(match opts.format {
        IndexFormat::Json if opts.compact => serde_json::to_string(&tree)?,
        IndexFormat::Json => serde_json::to_string_pretty(&tree)?,
        IndexFormat::Text => {
            let mut s = String::new();
            text(&tree, "", true, true, opts, &mut s);
            if let Some(end) = &opts.footer {
                let _ = writeln!(s, "\n{end}");
            }
            s
        }
        IndexFormat::Xml => {
            let mut s = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
            xml(&tree, 0, &mut s);
            s
        }
        IndexFormat::Html => html(&tree, opts),
    })
}

fn strip_sizes(n: &mut Node) {
    n.size = None;
    n.children.iter_mut().for_each(strip_sizes);
}

pub fn human_size(b: u64) -> String {
    const U: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]) }
}

fn text(n: &Node, prefix: &str, root: bool, last: bool, opts: &IndexOptions, out: &mut String) {
    let label = if opts.show_sizes { format!("{} ({})", n.name, human_size(n.size.unwrap_or(0))) } else { n.name.clone() };
    // Control characters in names could forge lines or terminal escapes.
    let label: String = label.chars().map(|c| if c.is_control() { '?' } else { c }).collect();
    if root {
        let _ = writeln!(out, "{label}{}", if n.is_dir { "/" } else { "" });
    } else if opts.plain {
        let _ = writeln!(out, "{prefix}    {label}{}", if n.is_dir { "/" } else { "" });
    } else {
        let _ = writeln!(out, "{prefix}{}{label}{}", if last { "└── " } else { "├── " }, if n.is_dir { "/" } else { "" });
    }
    let child_prefix = if root { String::new() } else { format!("{prefix}{}", if last || opts.plain { "    " } else { "│   " }) };
    let len = n.children.len();
    for (i, c) in n.children.iter().enumerate() {
        text(c, &child_prefix, false, i + 1 == len, opts, out);
    }
}

/// Escape text for HTML and XML content and attribute values.
pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c if c.is_control() && c != '\t' => o.push('\u{fffd}'),
            c => o.push(c),
        }
    }
    o
}

fn xml(n: &Node, depth: usize, out: &mut String) {
    let ind = "  ".repeat(depth);
    let tag = if n.is_dir { "folder" } else { "file" };
    let size = n.size.map(|s| format!(" size=\"{s}\"")).unwrap_or_default();
    if n.children.is_empty() {
        let _ = writeln!(out, "{ind}<{tag} name=\"{}\"{size}/>", escape(&n.name));
    } else {
        let _ = writeln!(out, "{ind}<{tag} name=\"{}\"{size}>", escape(&n.name));
        for c in &n.children {
            xml(c, depth + 1, out);
        }
        let _ = writeln!(out, "{ind}</{tag}>");
    }
}

fn html_node(n: &Node, sizes: bool, open: bool, out: &mut String) {
    let size = if sizes { format!("<span class=\"size\">{}</span>", human_size(n.size.unwrap_or(0))) } else { String::new() };
    if n.is_dir {
        let counts = format!("<span class=\"count\">{} folders, {} files</span>", n.dir_count, n.file_count);
        let _ = write!(
            out,
            "<details{}><summary><span class=\"name dir\">{}</span>{counts}{size}</summary><ul>",
            if open { " open" } else { "" },
            escape(&n.name)
        );
        for c in &n.children {
            out.push_str("<li>");
            html_node(c, sizes, false, out);
            out.push_str("</li>");
        }
        out.push_str("</ul></details>");
    } else {
        let _ = write!(out, "<div class=\"file\"><span class=\"name\">{}</span>{size}</div>", escape(&n.name));
    }
}

const STYLE: &str = r#":root{--bg:#fafafa;--fg:#1f2328;--muted:#6e7781;--line:#d0d7de;--accent:#0969da;--hover:#eaeef2}
@media (prefers-color-scheme: dark){:root{--bg:#0d1117;--fg:#e6edf3;--muted:#8d96a0;--line:#30363d;--accent:#4493f8;--hover:#161b22}}
body{margin:0;padding:24px 16px;background:var(--bg);color:var(--fg);font:14px/1.5 system-ui,-apple-system,"Segoe UI",sans-serif}
main{max-width:960px;margin:0 auto}
h1{font-size:20px;font-weight:600;margin:0 0 4px} p.meta{color:var(--muted);margin:0 0 16px}
ul{list-style:none;margin:0;padding-left:20px;border-left:1px solid var(--line)}
li{margin:0} summary{cursor:pointer;padding:2px 6px;border-radius:6px;display:flex;gap:12px;align-items:baseline}
summary:hover,.file:hover{background:var(--hover)}
.file{padding:2px 6px 2px 22px;border-radius:6px;display:flex;gap:12px}
.name{flex:1;overflow-wrap:anywhere} .dir{font-weight:600;color:var(--accent)}
.size,.count{color:var(--muted);font-variant-numeric:tabular-nums;white-space:nowrap}"#;

fn html(tree: &Node, opts: &IndexOptions) -> String {
    let sizes = opts.show_sizes;
    // Nothing in a style sheet may end the style element.
    let css = opts.css.as_deref().map_or_else(|| STYLE.to_string(), |c| c.replace("</", "<\\/"));
    let footer = opts.footer.as_deref().map(|f| format!("<p class=\"meta footer\">{}</p>\n", escape(f))).unwrap_or_default();
    let mut body = String::new();
    html_node(tree, sizes, true, &mut body);
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">
<title>Index of {title}</title>
<style>
{css}
</style></head><body><main>
<h1>Index of {title}</h1><p class="meta">{dirs} folders, {files} files{total}</p>
{body}
{footer}</main></body></html>
"#,
        title = escape(&tree.name),
        dirs = tree.dir_count,
        files = tree.file_count,
        total = if sizes { format!(", {}", human_size(tree.size.unwrap_or(0))) } else { String::new() },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    const HTML_NAME: &str = "<script>alert(1)&'\".txt";
    #[cfg(not(unix))]
    const HTML_NAME: &str = "alert(1)&'.txt";
    #[cfg(unix)]
    const HTML_ESCAPED: &str = "&lt;script&gt;alert(1)&amp;&#39;&quot;.txt";
    #[cfg(not(unix))]
    const HTML_ESCAPED: &str = "alert(1)&amp;&#39;.txt";

    fn fixture() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("sub/deeper")).unwrap();
        // File names that are HTML: they must come out escaped. Windows doesn't allow
        // `<`, `>` or `"` in file names, so there the same check uses `&` and `'`.
        std::fs::write(d.path().join(HTML_NAME), b"xss").unwrap();
        #[cfg(unix)]
        std::fs::write(d.path().join("<img src=x onerror=alert(1)>"), b"xss").unwrap();
        std::fs::write(d.path().join("sub/a.txt"), b"hello").unwrap();
        std::fs::write(d.path().join("sub/deeper/b.bin"), vec![0u8; 2048]).unwrap();
        std::fs::write(d.path().join(".hidden"), b"h").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(d.path(), d.path().join("sub/loop")).unwrap();
        d
    }

    #[test]
    fn html_is_escaped() {
        let d = fixture();
        let out = index(d.path(), &IndexOptions::default()).unwrap();
        assert!(!out.contains("<script>") && !out.contains("<img"));
        assert!(out.contains(HTML_ESCAPED), "{out}");
        #[cfg(unix)]
        assert!(out.contains("&lt;img src=x onerror=alert(1)&gt;"));
        assert!(!out.contains(".hidden"));
        assert!(out.contains("a.txt"));
    }

    #[test]
    fn formats() {
        let d = fixture();
        let o = |format| IndexOptions { format, include_hidden: true, ..Default::default() };
        let j: serde_json::Value = serde_json::from_str(&index(d.path(), &o(IndexFormat::Json)).unwrap()).unwrap();
        assert!(j["children"].as_array().unwrap().iter().any(|c| c["name"] == "sub"));
        let x = index(d.path(), &o(IndexFormat::Xml)).unwrap();
        assert!(x.contains(&format!("name=\"{HTML_ESCAPED}\"")), "{x}");
        let t = index(d.path(), &o(IndexFormat::Text)).unwrap();
        assert!(t.contains("└── ") && t.contains(".hidden"));
        let shallow = index(d.path(), &IndexOptions { format: IndexFormat::Text, max_depth: 1, ..Default::default() }).unwrap();
        assert!(!shallow.contains("a.txt"));
    }

    #[test]
    fn looks_can_be_chosen() {
        let d = fixture();
        let made = |o: IndexOptions| index(d.path(), &o).unwrap();
        let t = made(IndexOptions { format: IndexFormat::Text, plain: true, full_path: true, footer: Some("The end".into()), ..Default::default() });
        assert!(!t.contains('│') && !t.contains("── ") && t.contains("\n        a.txt") && t.ends_with("\nThe end\n"), "{t}");
        assert!(t.starts_with(&d.path().display().to_string()), "{t}");
        let j = made(IndexOptions { format: IndexFormat::Json, compact: true, ..Default::default() });
        assert_eq!(j.lines().count(), 1);
        let h = made(IndexOptions { css: Some("p{color:red}</style><script>".into()), footer: Some("<b>".into()), ..Default::default() });
        assert!(h.contains("p{color:red}") && h.matches("</style>").count() == 1 && !h.contains("--accent") && h.contains("&lt;b&gt;"), "{h}");
        assert!(made(IndexOptions::default()).contains(":root{--bg:"));
    }

    #[test]
    fn cancel_stops_the_walk() {
        let d = fixture();
        let cancel = Arc::new(AtomicBool::new(true));
        assert!(index(d.path(), &IndexOptions { cancel: Some(cancel.clone()), ..Default::default() }).is_err());
        cancel.store(false, Ordering::Relaxed);
        assert!(index(d.path(), &IndexOptions { cancel: Some(cancel), ..Default::default() }).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn windows_hidden_attribute_is_skipped() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("secret")).unwrap();
        std::fs::write(d.path().join("secret/inside.txt"), b"x").unwrap();
        std::fs::write(d.path().join("shown.txt"), b"x").unwrap();
        let ok = std::process::Command::new("attrib").arg("+h").arg(d.path().join("secret")).status().unwrap();
        assert!(ok.success());
        let t = index(d.path(), &IndexOptions { format: IndexFormat::Text, ..Default::default() }).unwrap();
        assert!(t.contains("shown.txt") && !t.contains("secret") && !t.contains("inside.txt"), "{t}");
        let t = index(d.path(), &IndexOptions { format: IndexFormat::Text, include_hidden: true, ..Default::default() }).unwrap();
        assert!(t.contains("secret") && t.contains("inside.txt"), "{t}");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_loops_terminate() {
        let d = fixture();
        let t = index(d.path(), &IndexOptions { format: IndexFormat::Text, follow_symlinks: true, ..Default::default() }).unwrap();
        assert!(t.contains("symlink loop"));
        let t = index(d.path(), &IndexOptions { format: IndexFormat::Text, ..Default::default() }).unwrap();
        assert!(t.contains("loop") && !t.contains("symlink loop"));
    }
}
