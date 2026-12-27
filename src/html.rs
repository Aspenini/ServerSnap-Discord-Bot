use anyhow::{Context, Result};

use crate::model::ServerData;

const TEMPLATE: &str = include_str!("viewer.html");
const PLACEHOLDER: &str = "__SERVER_DATA__";

/// Builds the full `archive.html` document for a guild.
///
/// The archive is embedded as a JSON blob and rendered client-side. The viewer
/// only ever creates text nodes from it, so message content can't inject markup.
pub fn render(server: &ServerData) -> Result<String> {
    // Inside a script element, `</script>` ends it and `<!--` changes how the
    // rest is parsed. In JSON `<` only occurs within strings, where the escape
    // means the same thing.
    let data = serde_json::to_string(server)
        .context("serializing the archive")?
        .replace('<', "\\u003c");
    Ok(TEMPLATE.replacen(PLACEHOLDER, &data, 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_cannot_escape_the_data_element() {
        let name = "<!--<script></script> __SERVER_DATA__".to_string();
        let server = ServerData {
            name: name.clone(),
            ..Default::default()
        };
        let page = render(&server).unwrap();

        let start = page.find(r#"type="application/json">"#).unwrap() + 24;
        let json = &page[start..start + page[start..].find("</script>").unwrap()];
        assert!(!json.contains('<'));
        let parsed: ServerData = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.name, name);
    }
}
