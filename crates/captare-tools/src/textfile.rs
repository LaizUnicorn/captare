//! Text and links as files: what text recognition, QR codes and shortened links are saved as.

use anyhow::{Result, ensure};
use captare_core::config::{LinkFileType, TextFileType};

/// `text` as the contents of a file of type `t`.
pub fn text_file(t: TextFileType, text: &str) -> Result<Vec<u8>> {
    Ok(match t {
        TextFileType::Txt | TextFileType::Md => text.as_bytes().to_vec(),
        TextFileType::Rtf => rtf(text).into_bytes(),
        TextFileType::Csv => csv(text).into_bytes(),
        TextFileType::Docx => docx(text)?,
    })
}

/// A file of type `t` that opens `url`. Only web links: a shortcut to a file or a program
/// (which a QR code may hold) is never made.
pub fn link_file(t: LinkFileType, url: &str) -> Result<Vec<u8>> {
    let url = web_link(url).ok_or_else(|| anyhow::anyhow!("not an http(s) link"))?;
    Ok(match t {
        LinkFileType::Url => format!("[InternetShortcut]\r\nURL={url}\r\n"),
        LinkFileType::Webloc => format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>URL</key>\n\t<string>{}</string>\n</dict>\n</plist>\n",
            escaped(&url)
        ),
        // In a desktop entry's text a backslash starts an escape.
        LinkFileType::Desktop => format!("[Desktop Entry]\nType=Link\nName={0}\nURL={0}\nIcon=text-html\n", url.replace('\\', "\\\\")),
        LinkFileType::Html => format!(
            "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<meta http-equiv=\"refresh\" content=\"0; url={0}\">\n<title>{0}</title>\n</head>\n<body>\n<a href=\"{0}\">{0}</a>\n</body>\n</html>\n",
            escaped(&url)
        ),
    }
    .into_bytes())
}

/// `s` as a web link in plain ASCII (other characters and spaces percent-encoded), if it is one.
pub fn web_link(s: &str) -> Option<String> {
    let s = s.trim();
    if s.contains(char::is_whitespace) || s.contains(char::is_control) {
        return None;
    }
    let u = url::Url::parse(s).ok()?;
    (matches!(u.scheme(), "http" | "https") && u.has_host()).then(|| u.to_string())
}

/// The host of a web link, for the name of its file ("example.com").
pub fn link_host(s: &str) -> Option<String> {
    let u = url::Url::parse(&web_link(s)?).ok()?;
    u.host_str().map(|h| h.trim_start_matches("www.").to_string())
}

/// For XML and HTML, in text and in quoted attributes. XML has no control characters.
fn escaped(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if c < ' ' || matches!(c, '\u{fffe}' | '\u{ffff}') => {}
            c => out.push(c),
        }
    }
    out
}

fn rtf(text: &str) -> String {
    let mut out = String::from("{\\rtf1\\ansi\\ansicpg1252\\deff0\\uc1{\\fonttbl{\\f0 Calibri;}}\\f0\\fs22\n");
    for (i, line) in text.lines().enumerate() {
        if i > 0 {
            out.push_str("\\par\n");
        }
        for c in line.chars() {
            match c {
                '\\' | '{' | '}' => {
                    out.push('\\');
                    out.push(c);
                }
                '\t' => out.push_str("\\tab "),
                ' '..='~' => out.push(c),
                c if c < ' ' => {}
                // Signed 16-bit numbers, with "?" for programs that can't show them.
                c => {
                    for u in c.encode_utf16(&mut [0; 2]) {
                        out.push_str(&format!("\\u{}?", *u as i16));
                    }
                }
            }
        }
    }
    out.push_str("}\n");
    out
}

/// A row for each line, a column for each tab. Starts with a byte order mark, without which
/// Excel misreads anything but English letters.
fn csv(text: &str) -> String {
    let mut out = String::from('\u{feff}');
    for line in text.lines() {
        let cells: Vec<String> = line.split('\t').map(csv_cell).collect();
        out.push_str(&cells.join(","));
        out.push_str("\r\n");
    }
    out
}

fn csv_cell(s: &str) -> String {
    // Read text may come from anyone's page: a spreadsheet must not run it as a formula.
    // Numbers stay numbers.
    let formula = s.trim_start().starts_with(['=', '@']) || (s.trim_start().starts_with(['+', '-']) && s.trim().parse::<f64>().is_err());
    let s = if formula { format!("'{s}") } else { s.to_string() };
    if s.contains([',', ';', '"', '\r', '\n']) || s != s.trim() { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}

/// The smallest document Word, LibreOffice and Google Docs open: a paragraph for each line.
fn docx(text: &str) -> Result<Vec<u8>> {
    use std::io::Write as _;
    const TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    const RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    ensure!(text.len() < 256 << 20, "the text is too long for a document");
    let mut doc = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>");
    for line in text.lines() {
        doc.push_str("<w:p><w:r>");
        for (i, part) in line.split('\t').enumerate() {
            if i > 0 {
                doc.push_str("<w:tab/>");
            }
            doc.push_str(&format!("<w:t xml:space=\"preserve\">{}</w:t>", escaped(part)));
        }
        doc.push_str("</w:r></w:p>");
    }
    doc.push_str("</w:body></w:document>");
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in [("[Content_Types].xml", TYPES), ("_rels/.rels", RELS), ("word/document.xml", &doc)] {
        z.start_file(name, opts)?;
        z.write_all(data.as_bytes())?;
    }
    Ok(z.finish()?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: TextFileType, s: &str) -> String {
        String::from_utf8(text_file(t, s).unwrap()).unwrap()
    }

    fn link(t: LinkFileType, s: &str) -> String {
        String::from_utf8(link_file(t, s).unwrap()).unwrap()
    }

    #[test]
    fn plain_types_keep_the_text() {
        let s = "# a <b> & \u{e9}\nline 2\n";
        assert_eq!((text(TextFileType::Txt, s), text(TextFileType::Md, s)), (s.to_string(), s.to_string()));
    }

    #[test]
    fn rich_text() {
        let r = text(TextFileType::Rtf, "a{b}\\c\n\u{e9}\u{1f600}\tx");
        assert!(r.starts_with("{\\rtf1") && r.ends_with("}\n") && r.is_ascii());
        assert!(r.contains("a\\{b\\}\\\\c\\par\n\\u233?\\u-10179?\\u-8704?\\tab x"), "{r}");
    }

    #[test]
    fn tables() {
        let c = text(TextFileType::Csv, "name\tprice\nTea, green\t-4.50\n=HYPERLINK(\"x\")\t- item\n");
        assert_eq!(c, "\u{feff}name,price\r\n\"Tea, green\",-4.50\r\n\"'=HYPERLINK(\"\"x\"\")\",'- item\r\n");
    }

    #[test]
    fn documents() {
        use std::io::Read as _;
        let d = text_file(TextFileType::Docx, "a <b> & c\n\u{1}\u{e9}\tz").unwrap();
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(d)).unwrap();
        assert_eq!(z.len(), 3);
        let mut x = String::new();
        z.by_name("word/document.xml").unwrap().read_to_string(&mut x).unwrap();
        assert!(x.contains(">a &lt;b&gt; &amp; c</w:t></w:r></w:p>"), "{x}");
        assert!(x.contains(">\u{e9}</w:t><w:tab/><w:t xml:space=\"preserve\">z</w:t>"), "{x}");
    }

    #[test]
    fn link_files() {
        let u = "https://example.com/a?b=1&c=%20\"";
        assert_eq!(link(LinkFileType::Url, u), "[InternetShortcut]\r\nURL=https://example.com/a?b=1&c=%20%22\r\n");
        assert!(link(LinkFileType::Webloc, u).contains("<string>https://example.com/a?b=1&amp;c=%20%22</string>"));
        assert!(link(LinkFileType::Desktop, u).contains("\nType=Link\n") && link(LinkFileType::Desktop, u).contains("\nURL=https://example.com/a?b=1&c=%20%22\n"));
        assert!(link(LinkFileType::Html, u).contains("href=\"https://example.com/a?b=1&amp;c=%20%22\""));
    }

    #[test]
    fn only_web_links() {
        for bad in ["file:///C:/x.exe", "\\\\host\\share", "javascript:alert(1)", "https://a.example/\nIconFile=x", "hello", "example.com", ""] {
            assert!(web_link(bad).is_none(), "{bad:?}");
            assert!(link_file(LinkFileType::Url, bad).is_err(), "{bad:?}");
        }
        assert_eq!(web_link(" https://b\u{fc}cher.example/\u{e9} ").as_deref(), Some("https://xn--bcher-kva.example/%C3%A9"));
        assert_eq!(link_host("https://www.example.com/x").as_deref(), Some("example.com"));
    }
}
