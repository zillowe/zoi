//! Reads `AppStream` catalogues: what desktop applications say about
//! themselves in the `MetaInfo` files their packages ship.

use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, Read as _};
use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use flate2::read::GzDecoder;
use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};

use crate::model::{Category, Picture, Shot};

/// The most of a catalogue that is read, unpacked.
const MAX_BYTES: u64 = 256 * 1024 * 1024;

/// The most of one component that is read. The largest in Fedora's and
/// Flathub's catalogues have a third of it.
const MAX_PIECE: u64 = 4 * 1024 * 1024;

/// What ends a component.
const END: &[u8] = b"</component>";

/// What a component says about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Component {
    /// Its ID (`org.gimp.GIMP`).
    pub id: String,
    /// The other IDs it goes by.
    pub provides: Vec<String>,
    /// The IDs of what it is an add-on for.
    pub extends: Vec<String>,
    /// The package that installs it (`name`, or `name:sub`), if one does.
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
    /// Its names and the words to find it by in other languages.
    pub translated: Vec<String>,
    /// Its newest version.
    pub version: Option<String>,
    /// Its SPDX licence expression.
    pub license: Option<String>,
    /// Its source code.
    pub code: Option<String>,
    /// What Flatpak installs it by (`app/org.gimp.GIMP/x86_64/stable`).
    pub flatpak: Option<String>,
    /// Whether Flathub says that it comes from who makes it.
    pub verified: bool,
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
    let root = document.root_element();
    let media = media(root);
    Ok(root
        .children()
        .filter(|n| n.has_tag_name("component"))
        .filter_map(|node| component(node, icons, media))
        .filter(|component| !component.package.is_empty())
        .collect())
}

/// Reads the applications in the compressed catalogue `path` that Flatpak
/// installs, with their icons in `icons`.
///
/// # Errors
///
/// Returns an error if the file cannot be read to its end, or nothing in it
/// is a catalogue.
pub fn read_flatpaks(path: &Path, icons: &Path) -> Result<Vec<Component>> {
    let file = fs::File::open(path)?;
    let unpacked = GzDecoder::new(file).take(2 * MAX_BYTES);
    flatpaks(std::io::BufReader::new(unpacked), icons)
        .with_context(|| format!("reading {}", path.display()))
}

/// Reads what the application `id` says of itself in the compressed `path`
/// among its own files, with its icons in `icons`; `None` when it is not
/// there.
///
/// # Errors
///
/// Returns an error if the file cannot be read or is not a catalogue.
pub fn read_installed(
    path: &Path,
    icons: &Path,
    id: &str
) -> Result<Option<Component>> {
    let unpacked = GzDecoder::new(fs::File::open(path)?).take(4 * MAX_PIECE);
    let all = components(std::io::BufReader::new(unpacked), icons)
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(all
        .into_iter()
        .find(|one| one.id.strip_suffix(".desktop").unwrap_or(&one.id) == id))
}

/// Reads what the application `id` says of itself in a compressed catalogue,
/// without its icon; `None` when it says nothing, or that cannot be read.
#[must_use]
pub fn read_packed(packed: &[u8], id: &str) -> Option<Component> {
    let unpacked = GzDecoder::new(packed).take(4 * MAX_PIECE);
    components(std::io::BufReader::new(unpacked), Path::new(""))
        .ok()?
        .into_iter()
        .find(|one| one.id.strip_suffix(".desktop").unwrap_or(&one.id) == id)
}

/// Those of [`components`] that Flatpak installs.
fn flatpaks(catalogue: impl BufRead, icons: &Path) -> Result<Vec<Component>> {
    let mut found = components(catalogue, icons)?;
    found.retain(|component| component.flatpak.is_some());
    Ok(found)
}

/// Reads a catalogue piece by piece: Flathub's has 54 MB, of which only one
/// component at a time is kept. One that cannot be read is left out.
fn components(
    mut catalogue: impl BufRead,
    icons: &Path
) -> Result<Vec<Component>> {
    let mut found = Vec::new();
    let mut piece = Vec::new();
    let mut too_large = false;
    let mut base = None;
    let mut is_one = false;
    loop {
        let count = catalogue
            .by_ref()
            .take(MAX_PIECE)
            .read_until(b'>', &mut piece)?;
        if count == 0 {
            break;
        }
        if !is_one && let Some(header) = header(&piece) {
            is_one = true;
            base = Document::parse(&format!("{header}</components>"))
                .ok()
                .and_then(|d| media(d.root_element()).map(String::from));
            piece.clear();
        } else if piece.ends_with(END) {
            if !std::mem::take(&mut too_large) {
                found.extend(one_component(&piece, icons, base.as_deref()));
            }
            piece.clear();
        } else if piece.len() as u64 > MAX_PIECE {
            too_large = true;
            // Its end may have begun.
            piece.drain(..piece.len().saturating_sub(END.len()));
        }
    }
    ensure!(is_one, "it is not a catalogue");
    Ok(found)
}

/// The tag `<components …>`, when `piece` ends with it.
fn header(piece: &[u8]) -> Option<&str> {
    let start = piece.iter().rposition(|byte| *byte == b'<')?;
    std::str::from_utf8(piece.get(start..)?)
        .ok()
        .filter(|tag| tag.starts_with("<components") && tag.ends_with('>'))
}

/// Reads the component that `piece` ends with.
fn one_component(
    piece: &[u8],
    icons: &Path,
    media: Option<&str>
) -> Option<Component> {
    let text = std::str::from_utf8(piece).ok()?;
    let document =
        Document::parse(text.get(text.find("<component")?..)?).ok()?;
    component(document.root_element(), icons, media)
}

/// Where the pictures of the catalogue `root` are that it names without an
/// address.
fn media<'a>(root: Node<'a, '_>) -> Option<&'a str> {
    root.attribute("media_baseurl")
        .filter(|base| base.starts_with("https://"))
}

/// The address of the picture `name`, which may be one in `media`.
fn address(name: &str, media: Option<&str>) -> Option<String> {
    if name.starts_with("https://") {
        return Some(name.to_string());
    }
    let base = media?.trim_end_matches('/');
    (!name.is_empty() && !name.contains("://"))
        .then(|| format!("{base}/{}", name.trim_start_matches('/')))
}

/// Whether `node` is a translation.
fn is_translation(node: Node<'_, '_>) -> bool {
    node.attributes().any(|a| a.name() == "lang")
}

/// The names of a component and the words to find it by in other languages,
/// each once. Some catalogues translate the list of words, some each word.
fn translated(node: Node<'_, '_>) -> Vec<String> {
    let names = node
        .children()
        .filter(|n| n.has_tag_name("name") && is_translation(*n));
    let words = node
        .children()
        .filter(|n| n.has_tag_name("keywords"))
        .flat_map(|list| {
            list.children().filter(move |n| {
                n.is_element() && (is_translation(list) || is_translation(*n))
            })
        });
    let mut all: Vec<String> = names.chain(words).map(all_text).collect();
    all.retain(|word| !word.is_empty());
    all.sort_unstable();
    all.dedup();
    all
}

/// The newest version that is not a preview, else the newest.
fn version(node: Node<'_, '_>) -> Option<String> {
    let releases = || {
        node.children()
            .filter(|n| n.has_tag_name("releases"))
            .flat_map(|n| n.children())
            .filter(|n| n.has_tag_name("release"))
    };
    releases()
        .find(|n| n.attribute("type") != Some("development"))
        .or_else(|| releases().next())
        .and_then(|n| n.attribute("version"))
        .map(crate::process::plain)
        .filter(|version| !version.is_empty())
}

/// Whether Flathub has checked who a component comes from.
fn verified(node: Node<'_, '_>) -> bool {
    node.children()
        .filter(|n| n.has_tag_name("custom") || n.has_tag_name("metadata"))
        .flat_map(|n| n.children())
        .any(|n| {
            n.attribute("key") == Some("flathub::verification::verified")
                && all_text(n) == "true"
        })
}

/// The children of `node` named `name` that are not translations.
fn untranslated<'a, 'i: 'a>(
    node: Node<'a, 'i>,
    name: &'a str
) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children()
        .filter(move |n| n.has_tag_name(name) && !is_translation(*n))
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

/// Reads one component, with its pictures in `icons` and at `media`; `None`
/// when it is not software of its own.
fn component(
    node: Node<'_, '_>,
    icons: &Path,
    media: Option<&str>
) -> Option<Component> {
    let kind = node.attribute("type").unwrap_or("generic");
    let is_add_on = kind == "addon";
    if !matches!(
        kind,
        "addon"
            | "desktop-application"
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
    let url = |kind| {
        node.children()
            .find(|n| {
                n.has_tag_name("url") && n.attribute("type") == Some(kind)
            })
            .map(all_text)
    };
    let provides = node
        .children()
        .filter(|n| n.has_tag_name("provides"))
        .flat_map(|n| n.children())
        .filter(|n| n.has_tag_name("id"))
        .map(all_text)
        .collect();
    let flatpak = node
        .children()
        .find(|n| {
            n.has_tag_name("bundle") && n.attribute("type") == Some("flatpak")
        })
        .map(all_text);
    // Zoi's add-ons are packages like others, and one that is an application
    // for Flatpak is not listed with what it is for.
    if is_add_on
        && !flatpak
            .as_deref()
            .is_some_and(|name| name.starts_with("runtime/"))
    {
        return None;
    }
    let extends = node
        .children()
        .filter(|n| n.has_tag_name("extends"))
        .map(all_text)
        .collect();
    let keywords = untranslated(node, "keywords")
        .flat_map(|n| {
            n.children()
                .filter(|n| n.is_element() && !is_translation(*n))
                .map(all_text)
        })
        .collect();
    let launch = node
        .children()
        .find(|n| {
            n.has_tag_name("launchable")
                && n.attribute("type") == Some("desktop-id")
        })
        .map(all_text);
    Some(Component {
        id: text_of(node, "id").unwrap_or_default(),
        provides,
        extends,
        package: text_of(node, "pkgname").unwrap_or_default(),
        title: text_of(node, "name")?,
        summary: text_of(node, "summary").unwrap_or_default(),
        description: untranslated(node, "description")
            .next()
            .map(markdown)
            .unwrap_or_default(),
        icon: icon(node, icons, media),
        screenshots: screenshots(node, media),
        categories,
        author,
        website: url("homepage"),
        keywords,
        translated: translated(node),
        version: version(node),
        license: text_of(node, "project_license"),
        code: url("vcs-browser"),
        flatpak,
        verified: verified(node),
        launch,
        graphical: kind != "console-application"
    })
}

/// The largest icon of a component that is in `icons`, else its remote one.
fn icon(
    node: Node<'_, '_>,
    icons: &Path,
    media: Option<&str>
) -> Option<Picture> {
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
                .and_then(|n| address(&all_text(n), media))
                .map(Picture::Url)
        })
}

/// The screenshots of a component, the default one first.
fn screenshots(node: Node<'_, '_>, media: Option<&str>) -> Vec<Shot> {
    let mut found: Vec<(bool, Shot)> = node
        .children()
        .filter(|n| n.has_tag_name("screenshots"))
        .flat_map(|n| n.children())
        .filter(|n| n.has_tag_name("screenshot"))
        .filter_map(|n| {
            let mut images: Vec<_> = untranslated(n, "image")
                .filter_map(|i| {
                    let pixels = |name| {
                        i.attribute(name)
                            .and_then(|side| side.parse::<u32>().ok())
                            .unwrap_or(0)
                    };
                    let size = (pixels("width"), pixels("height"));
                    let source = i.attribute("type") == Some("source");
                    Some((size, source, address(&all_text(i), media)?))
                })
                .collect();
            // Wide enough for the large view, and no larger than needed.
            images.sort_by_key(|((width, _), source, _)| {
                (!(1200..=2600).contains(width), !source, u32::MAX - width)
            });
            // They are all of the same shape.
            let size = images
                .iter()
                .map(|(size, ..)| *size)
                .find(|(width, height)| *width > 0 && *height > 0);
            let (_, _, url) = images.into_iter().next()?;
            Some((
                n.attribute("type") == Some("default"),
                Shot {
                    picture: Picture::Url(url),
                    caption: text_of(n, "caption").unwrap_or_default(),
                    size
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
    for block in node.children().filter(|n| !is_translation(*n)) {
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
pub(crate) fn escape(text: &str) -> String {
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
            let shots = screenshots(document.root_element(), None);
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
                    caption: "The canvas".into(),
                    size: Some((1600, 900))
                },
                Shot {
                    picture: Picture::Url("https://example.org/b.png".into()),
                    caption: String::new(),
                    size: Some((1600, 900))
                }
            ]
        );
        // The cached icon's name leaves the icon directory: not used.
        assert_eq!(
            draw.icon,
            Some(Picture::Url("https://example.org/icon.png".into()))
        );
    }

    /// A catalogue as Flatpak's remotes have them: an application, one that
    /// is broken, an add-on, a tool and a package of the distribution.
    #[cfg(target_os = "linux")]
    const FLATPAKS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<components version="0.16" origin="flatpak" media_baseurl="https://media.example.org/media/">
  <component type="desktop-application">
    <id>org.example.Paint</id>
    <name>Paint</name><name xml:lang="de">Farbe &amp; Pinsel</name>
    <description><p>For &lt;everyone&gt;.</p></description>
    <keywords><keyword>draw</keyword><keyword xml:lang="fr">dessin</keyword></keywords>
    <keywords xml:lang="de"><keyword>malen</keyword></keywords>
    <provides><binary>paint</binary><id>org.example.paint.desktop</id></provides>
    <project_license>GPL-3.0-or-later</project_license>
    <url type="vcs-browser">https://example.org/paint.git</url>
    <icon type="remote" width="128" height="128">org/paint.png</icon>
    <screenshots><screenshot type="default"><image type="source">org/shot.png</image></screenshot></screenshots>
    <releases>
      <release type="development" version="3.1~rc1"/>
      <release version="3.0"/><release version="2.9"/>
    </releases>
    <metadata><value key="flathub::verification::verified">true</value></metadata>
    <bundle type="flatpak" runtime="org.gnome.Platform/x86_64/51">app/org.example.Paint/x86_64/stable</bundle>
  </component>
  <component type="desktop-application"><id>org.example.Broken</id><name>&nothing;</name>
    <bundle type="flatpak">app/org.example.Broken/x86_64/stable</bundle></component>
  <component type="addon"><id>org.example.Paint.Brushes</id><name>Brushes</name>
    <extends>org.example.Paint</extends>
    <bundle type="flatpak">runtime/org.example.Paint.Brushes/x86_64/stable</bundle></component>
  <component type="console-application"><id>org.example.tool</id><name>tool</name>
    <bundle type="flatpak">app/org.example.tool/x86_64/stable</bundle></component>
  <component type="desktop-application"><id>org.example.Other</id><name>Other</name>
    <pkgname>other</pkgname></component>
</components>"#;

    /// The titles in `catalogue`, read in steps of `step` bytes.
    #[cfg(target_os = "linux")]
    fn titles(catalogue: &str, step: usize) -> Vec<String> {
        let reader =
            std::io::BufReader::with_capacity(step, catalogue.as_bytes());
        flatpaks(reader, Path::new("/nonexistent"))
            .expect("a catalogue")
            .into_iter()
            .map(|component| component.title)
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_catalogue_of_flatpaks_is_read_piece_by_piece() {
        for step in [1, 7, 64, 1 << 20] {
            assert_eq!(
                titles(FLATPAKS, step),
                ["Paint", "Brushes", "tool"],
                "{step}"
            );
        }
        let none = Path::new("/nonexistent");
        assert!(flatpaks(&b"<html>Sign in</html>"[..], none).is_err());
        assert!(flatpaks(&b""[..], none).is_err());
        let empty = "<components version=\"0.16\"/>";
        assert_eq!(titles(empty, 64), [] as [String; 0]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_component_that_is_too_large_is_left_out() {
        let large = usize::try_from(MAX_PIECE).expect("a size") + 100;
        for filling in ["x".repeat(large), "<p/>".repeat(large / 4)] {
            let start = FLATPAKS.find("<component type").expect("one");
            let (head, rest) = FLATPAKS.split_at(start);
            let catalogue = format!(
                "{head}<component \
                 type=\"desktop\"><name>Large</name>{filling}<bundle \
                 type=\"flatpak\">app/org.example.Large/x86_64/stable</\
                 bundle></component>{rest}"
            );
            assert_eq!(
                titles(&catalogue, 1 << 16),
                ["Paint", "Brushes", "tool"]
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_flatpak_says_what_it_is_and_where_it_is_from() {
        let found = flatpaks(FLATPAKS.as_bytes(), Path::new("/nonexistent"))
            .expect("a catalogue");
        let paint = found.first().expect("paint");
        assert_eq!(paint.id, "org.example.Paint");
        assert_eq!(paint.provides, ["org.example.paint.desktop"]);
        assert_eq!(
            paint.flatpak.as_deref(),
            Some("app/org.example.Paint/x86_64/stable")
        );
        assert_eq!(paint.version.as_deref(), Some("3.0"));
        assert_eq!(paint.license.as_deref(), Some("GPL-3.0-or-later"));
        assert_eq!(
            paint.code.as_deref(),
            Some("https://example.org/paint.git")
        );
        assert!(paint.verified);
        let brushes = found.get(1).expect("brushes");
        assert_eq!(brushes.extends, ["org.example.Paint"]);
        assert!(!found.get(2).expect("tool").verified);
        assert_eq!(paint.keywords, ["draw"]);
        assert_eq!(paint.translated, ["Farbe & Pinsel", "dessin", "malen"]);
        assert_eq!(paint.description, "For \\<everyone>.");
        assert_eq!(
            paint.icon,
            Some(Picture::Url(
                "https://media.example.org/media/org/paint.png".into()
            ))
        );
        assert_eq!(
            paint.screenshots.first().map(|shot| &shot.picture),
            Some(&Picture::Url(
                "https://media.example.org/media/org/shot.png".into()
            ))
        );
    }

    #[test]
    fn a_picture_is_only_fetched_from_https() {
        let media = Some("https://example.org/media");
        assert_eq!(
            address("a.png", media).as_deref(),
            Some("https://example.org/media/a.png")
        );
        assert_eq!(address("a.png", None), None);
        assert_eq!(address("http://example.org/a.png", media), None);
        assert_eq!(address("file:///etc/passwd", media), None);
        assert_eq!(address("", media), None);
    }
}
