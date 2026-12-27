//! What the makers write about their firmware, as plain text.

/// `text` without anything that could steer a terminal: names and notes come
/// from devices and servers.
pub(super) fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// The notes `markup` as plain text: `AppStream`'s paragraphs and lists, with
/// an empty line between them and a dash before each item.
///
/// Markup that cannot be read is given as it is.
pub(super) fn plain(markup: &str) -> String {
    let whole = format!("<notes>{markup}</notes>");
    let Ok(document) = roxmltree::Document::parse(&whole) else {
        return clean(markup);
    };
    let mut blocks: Vec<String> = Vec::new();
    for node in document.root_element().children() {
        let block = match node.tag_name().name() {
            "ul" | "ol" => node
                .children()
                .filter(roxmltree::Node::is_element)
                .map(|item| format!("- {}", words(item)))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => words(node)
        };
        if !block.is_empty() {
            blocks.push(block);
        }
    }
    clean(&blocks.join("\n\n"))
}

/// The text in `node`, on one line.
fn words(node: roxmltree::Node<'_, '_>) -> String {
    node.descendants()
        .filter(roxmltree::Node::is_text)
        .filter_map(|n| n.text())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_and_lists_become_text() {
        assert_eq!(
            plain(
                "<p>Fixes  a\n hang &amp; more.</p><ul><li>One</li><li>Two \
                 <em>and</em> three</li></ul><p/>"
            ),
            "Fixes a hang & more.\n\n- One\n- Two and three"
        );
        assert_eq!(plain("Only a line"), "Only a line");
        assert_eq!(plain(""), "");
        assert_eq!(plain("<p>broken"), "<p>broken");
    }

    #[test]
    fn nothing_steers_the_terminal() {
        assert_eq!(clean("Dock\u{1b}[2J\u{7}\r"), "Dock[2J");
        assert_eq!(plain("<p>a\u{9b}31mb</p>"), "a31mb");
    }
}
