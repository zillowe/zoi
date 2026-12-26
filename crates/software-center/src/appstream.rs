//! Reads `AppStream` catalogues: what desktop applications say about
//! themselves in the `MetaInfo` files their packages ship.

use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::path::Path;

use anyhow::{Context as _, Result};
use flate2::read::GzDecoder;
use roxmltree::{Document, Node};

use crate::model::{Category, Picture, Shot};

/// The most of a catalogue that is read, unpacked.
const MAX_BYTES: u64 = 256 * 1024 * 1024;

/// What a component says about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Component {
    /// The package that installs it (`name`, or `name:sub`).
    pub package: String,
    /// The name people see.
    pub title: String,
    /// One line about it.
    pub summary: String,
    /// All about it, as Markdown.
    pub description: String,
    /// Its icon.
    pub icon: Option<Picture>,
    /// Its screenshots, the default one first.
    pub screenshots: Vec<Shot>,
    /// What it is for.
    pub categories: Vec<Category>,
    /// Who makes it.
    pub author: Option<String>,
    /// Its website.
    pub website: Option<String>,
    /// Words to find it by.
    pub keywords: Vec<String>,
    /// Its desktop entry, to start it by.
    pub launch: Option<String>,
    /// It has a window.
    pub graphical: bool
}

/// Reads the compressed catalogue `path`, with its icons in `icons`
/// (`<size>/<file>.png`).
///
/// # Errors
///
/// Returns an error if the file cannot be read or is not a catalogue.
pub fn read(path: &Path, icons: &Path) -> Result<Vec<Component>> {
    let mut text = String::new();
    GzDecoder::new(fs::File::open(path)?)
        .take(MAX_BYTES)
        .read_to_string(&mut text)
        .with_context(|| format!("reading {}", path.display()))?;
    parse(&text, icons)
}

/// Parses a catalogue.
///
/// # Errors
///
/// Returns an error if it is not valid XML.
pub fn parse(text: &str, icons: &Path) -> Result<Vec<Component>> {
    let document = Document::parse(text)?;
    Ok(document
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("component"))
        .filter_map(|node| component(node, icons))
        .collect())
}

/// The children of `node` named `name` that are not translations.
fn untranslated<'a, 'i: 'a>(
    node: Node<'a, 'i>,
    name: &'a str
) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |n| {
        n.has_tag_name(name) && !n.attributes().any(|a| a.name() == "lang")
    })
}

/// The text of the first child of `node` named `name`.
fn text_of(node: Node<'_, '_>, name: &str) -> Option<String> {
    untranslated(node, name)
        .next()
        .map(all_text)
        .filter(|t| !t.is_empty())
}

/// All the text in `node`, with its white space collapsed.
fn all_text(node: Node<'_, '_>) -> String {
    let text: String = node
        .descendants()
        .filter_map(|n| n.is_text().then(|| n.text()).flatten())
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Reads one component; `None` when it is not software of its own or names
/// no package.
fn component(node: Node<'_, '_>, icons: &Path) -> Option<Component> {
    let kind = node.attribute("type").unwrap_or("generic");
    if !matches!(
        kind,
        "desktop-application"
            | "desktop"
            | "console-application"
            | "web-application"
    ) {
        return None;
    }
    let categories = node
        .children()
        .filter(|n| n.has_tag_name("categories"))
        .flat_map(|n| n.children())
        .filter_map(|n| Category::from_appstream(&all_text(n)))
        .fold(Vec::new(), |mut all, category| {
            if !all.contains(&category) {
                all.push(category);
            }
            all
        });
    let author = node
        .children()
        .find(|n| n.has_tag_name("developer"))
        .and_then(|n| text_of(n, "name"))
        .or_else(|| text_of(node, "developer_name"));
    let website = node
        .children()
        .find(|n| {
            n.has_tag_name("url") && n.attribute("type") == Some("homepage")
        })
        .map(all_text);
    let keywords = untranslated(node, "keywords")
        .flat_map(|n| n.children().filter(Node::is_element).map(all_text))
        .collect();
    let launch = node
        .children()
        .find(|n| {
            n.has_tag_name("launchable")
                && n.attribute("type") == Some("desktop-id")
        })
        .map(all_text);
    Some(Component {
        package: text_of(node, "pkgname")?,
        title: text_of(node, "name")?,
        summary: text_of(node, "summary").unwrap_or_default(),
        description: untranslated(node, "description")
            .next()
            .map(markdown)
            .unwrap_or_default(),
        icon: icon(node, icons),
        screenshots: screenshots(node),
        categories,
        author,
        website,
        keywords,
        launch,
        graphical: kind != "console-application"
    })
}

/// The largest icon of a component that is in `icons`, else its remote one.
fn icon(node: Node<'_, '_>, icons: &Path) -> Option<Picture> {
    let named = || node.children().filter(|n| n.has_tag_name("icon"));
    let mut cached: Vec<(u32, String)> = named()
        .filter(|n| n.attribute("type") == Some("cached"))
        .filter_map(|n| {
            let width: u32 = n.attribute("width")?.parse().ok()?;
            let file = all_text(n);
            // Only a plain file name: the catalogue is someone else's.
            (!file.contains('/') && !file.starts_with('.'))
                .then_some((width, file))
        })
        .collect();
    cached.sort_by_key(|(width, _)| std::cmp::Reverse(*width));
    cached
        .into_iter()
        .map(|(width, file)| icons.join(format!("{width}x{width}")).join(file))
        .find(|path| path.is_file())
        .map(Picture::File)
        .or_else(|| {
            named()
                .find(|n| n.attribute("type") == Some("remote"))
                .map(all_text)
                .filter(|url| url.starts_with("https://"))
                .map(Picture::Url)
        })
}

/// The screenshots of a component, the default one first.
fn screenshots(node: Node<'_, '_>) -> Vec<Shot> {
    let mut found: Vec<(bool, Shot)> = node
        .children()
        .filter(|n| n.has_tag_name("screenshots"))
        .flat_map(|n| n.children())
        .filter(|n| n.has_tag_name("screenshot"))
        .filter_map(|n| {
            let mut images: Vec<_> = untranslated(n, "image")
                .map(|i| {
                    let width = i
                        .attribute("width")
                        .and_then(|w| w.parse::<u32>().ok())
                        .unwrap_or(0);
                    let source = i.attribute("type") == Some("source");
                    (width, source, all_text(i))
                })
                .filter(|(_, _, url)| url.starts_with("https://"))
                .collect();
            // Wide enough for the large view, and no larger than needed.
            images.sort_by_key(|(width, source, _)| {
                (!(1200..=2600).contains(width), !source, u32::MAX - width)
            });
            let (_, _, url) = images.into_iter().next()?;
            Some((
                n.attribute("type") == Some("default"),
                Shot {
                    picture: Picture::Url(url),
                    caption: text_of(n, "caption").unwrap_or_default()
                }
            ))
        })
        .collect();
    found.sort_by_key(|(default, _)| !default);
    found.into_iter().map(|(_, shot)| shot).collect()
}

/// A description (`<p>`, `<ul>`, `<ol>`, with `<em>` and `<code>`) as
/// Markdown.
fn markdown(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    for block in node
        .children()
        .filter(|n| !n.attributes().any(|a| a.name() == "lang"))
    {
        match block.tag_name().name() {
            "p" => {
                let _ = write!(out, "{}\n\n", inline(block));
            }
            name @ ("ul" | "ol") => {
                for (index, item) in untranslated(block, "li").enumerate() {
                    if name == "ol" {
                        let _ = write!(out, "{}. ", index + 1);
                    } else {
                        out.push_str("- ");
                    }
                    let _ = writeln!(out, "{}", inline(item));
                }
                out.push('\n');
            }
            _ => {}
        }
    }
    out.trim_end().to_string()
}

/// The text of a paragraph or list item, as Markdown.
fn inline(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    for child in node.children() {
        if child.is_text() {
            out.push_str(&escape(child.text().unwrap_or_default()));
        } else if child.is_element() {
            let text = all_text(child);
            match child.tag_name().name() {
                "em" => {
                    let _ = write!(out, "*{}*", escape(&text));
                }
                "code" => {
                    let _ = write!(out, "`{text}`");
                }
                _ => out.push_str(&escape(&text))
            }
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` with the characters Markdown gives a meaning escaped.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '*' | '_' | '`' | '[' | ']' | '<' | '\\' | '#') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Our own two applications show pictures of themselves.
    #[test]
    fn our_own_applications_have_screenshots() {
        for text in [
            include_str!("../data/org.zillowe.SoftwareCenter.metainfo.xml"),
            include_str!(
                "../../installer-gui/data/org.zillowe.ZoiosInstaller.metainfo.\
                 xml"
            )
        ] {
            let document = Document::parse(text).expect("valid XML");
            let shots = screenshots(document.root_element());
            assert!(shots.len() >= 3, "{shots:?}");
            assert!(shots.iter().all(|shot| !shot.caption.is_empty()));
        }
    }

    /// A catalogue with an application, a tool, an add-on and a component
    /// without a package.
    const CATALOGUE: &str = r#"<?xml version="1.0"?>
<components version="1.0" origin="zoidberg">
  <component type="desktop-application">
    <id>org.example.Draw</id>
    <name>Draw</name>
    <name xml:lang="de">Zeichnen</name>
    <summary>Draw pictures</summary>
    <description>
      <p>Draw <em>anything</em> with
         snake_case names.</p>
      <p xml:lang="de">Alles zeichnen.</p>
      <ul><li>Layers</li><li>Run <code>draw --new</code></li></ul>
    </description>
    <developer id="org.example"><name>Example</name></developer>
    <url type="homepage">https://example.org</url>
    <categories><category>Graphics</category><category>2DGraphics</category></categories>
    <keywords><keyword>paint</keyword></keywords>
    <screenshots>
      <screenshot><image type="source" width="1600" height="900">https://example.org/b.png</image></screenshot>
      <screenshot type="default">
        <caption>The canvas</caption>
        <caption xml:lang="de">Die Leinwand</caption>
        <image type="thumbnail" width="224" height="126">https://example.org/a-small.png</image>
        <image type="source" width="1600" height="900">https://example.org/a.png</image>
      </screenshot>
      <screenshot><image type="source">http://example.org/insecure.png</image></screenshot>
    </screenshots>
    <icon type="cached" width="64" height="64">../../etc/passwd</icon>
    <icon type="remote" width="128" height="128">https://example.org/icon.png</icon>
    <pkgname>draw</pkgname>
  </component>
  <component type="console-application">
    <id>org.example.tool</id><name>tool</name><pkgname>suite:tool</pkgname>
  </component>
  <component type="addon">
    <id>org.example.addon</id><name>Add-on</name><pkgname>draw-addon</pkgname>
  </component>
  <component type="desktop-application">
    <id>org.example.none</id><name>No package</name>
  </component>
</components>"#;

    #[test]
    fn applications_and_tools_are_read() {
        let found =
            parse(CATALOGUE, Path::new("/nonexistent")).expect("a catalogue");
        assert_eq!(
            found.iter().map(|c| c.package.as_str()).collect::<Vec<_>>(),
            ["draw", "suite:tool"]
        );
        let draw = found.first().expect("draw");
        assert_eq!(draw.title, "Draw");
        assert_eq!(draw.author.as_deref(), Some("Example"));
        assert_eq!(draw.website.as_deref(), Some("https://example.org"));
        assert_eq!(draw.categories, [Category::Create]);
        assert_eq!(draw.keywords, ["paint"]);
        assert!(draw.graphical);
        assert!(!found.get(1).expect("tool").graphical);
    }

    #[test]
    fn a_description_becomes_markdown() {
        let found =
            parse(CATALOGUE, Path::new("/nonexistent")).expect("a catalogue");
        assert_eq!(
            found.first().expect("draw").description,
            "Draw *anything* with snake\\_case names.\n\n- Layers\n- Run \
             `draw --new`"
        );
    }

    #[test]
    fn pictures_are_https_and_the_default_comes_first() {
        let found =
            parse(CATALOGUE, Path::new("/nonexistent")).expect("a catalogue");
        let draw = found.first().expect("draw");
        assert_eq!(
            draw.screenshots,
            [
                Shot {
                    picture: Picture::Url("https://example.org/a.png".into()),
                    caption: "The canvas".into()
                },
                Shot {
                    picture: Picture::Url("https://example.org/b.png".into()),
                    caption: String::new()
                }
            ]
        );
        // The cached icon's name leaves the icon directory: not used.
        assert_eq!(
            draw.icon,
            Some(Picture::Url("https://example.org/icon.png".into()))
        );
    }
}
