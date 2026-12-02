//! Minimal XML reader for S3, WebDAV and Azure listings.

use super::*;

/// Minimal owned XML tree (namespace prefixes stripped).
#[derive(Debug, Default)]
pub(super) struct Xml {
    pub(super) name: String,
    pub(super) text: String,
    pub(super) children: Vec<Xml>,
}

impl Xml {
    pub(super) fn parse(input: &str) -> Result<Xml> {
        use quick_xml::events::Event;
        const MAX_NODES: usize = 200_000;
        let mut reader = quick_xml::Reader::from_str(input);
        let mut stack = vec![Xml::default()];
        let mut count = 0;
        let local = |n: &str| n.rsplit(':').next().unwrap_or(n).to_string();
        loop {
            match reader.read_event().map_err(|e| anyhow!("invalid XML: {e}"))? {
                Event::Start(e) => {
                    count += 1;
                    if count > MAX_NODES || stack.len() > 128 {
                        bail!("XML response too large");
                    }
                    stack.push(Xml { name: local(e.name().as_ref()), ..Default::default() });
                }
                Event::Empty(e) => {
                    count += 1;
                    if count > MAX_NODES {
                        bail!("XML response too large");
                    }
                    let node = Xml { name: local(e.name().as_ref()), ..Default::default() };
                    if let Some(top) = stack.last_mut() {
                        top.children.push(node);
                    }
                }
                Event::End(_) => {
                    if stack.len() > 1 {
                        let mut node = stack.pop().expect("len > 1");
                        node.text = node.text.trim().to_string();
                        if let Some(top) = stack.last_mut() {
                            top.children.push(node);
                        }
                    }
                }
                Event::Text(t) => {
                    let txt = t.xml10_content().into_owned();
                    let txt = quick_xml::escape::unescape(&txt).map(|c| c.into_owned()).unwrap_or(txt);
                    if let Some(top) = stack.last_mut() {
                        top.text.push_str(&txt);
                    }
                }
                Event::GeneralRef(r) => {
                    let name = r.to_string();
                    let ch = match name.as_str() {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        _ => r.resolve_char_ref().ok().flatten(),
                    };
                    if let (Some(c), Some(top)) = (ch, stack.last_mut()) {
                        top.text.push(c);
                    }
                }
                Event::CData(t) => {
                    if let Some(top) = stack.last_mut() {
                        top.text.push_str(&t);
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        let mut root = stack.into_iter().next().unwrap_or_default();
        root.text = root.text.trim().to_string();
        Ok(root)
    }

    pub(super) fn child(&self, name: &str) -> Option<&Xml> {
        self.children.iter().find(|c| c.name.eq_ignore_ascii_case(name))
    }

    pub(super) fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Xml> + 'a {
        self.children.iter().filter(move |c| c.name.eq_ignore_ascii_case(name))
    }

    pub(super) fn text_of(&self, name: &str) -> Option<&str> {
        self.child(name).map(|c| c.text.as_str())
    }

    /// The single top-level element.
    pub(super) fn root(&self) -> &Xml {
        self.children.first().unwrap_or(self)
    }
}
