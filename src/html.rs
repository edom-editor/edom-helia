//! The HTML `entry.render` returns, as text for a read-only buffer (what shr does for
//! helia-view.el), through the core's [`shr`]. What can be followed is recorded as
//! [`Target`]s on runs of the text, from the `data-*` attributes and classes helia puts on
//! its HTML; that is all of the rendering that is helia's.

use edom_api::shr::{self, Element, Inner, Mark};

/// What a run of a rendered entry leads to (helia-view.el's `helia-target`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    Entry(String),
    Author(String),
    Tag(String),
    Status(String),
    Kind(String),
    Date(String),
    /// The entry's source, relative to the project's root.
    Path(String),
    /// A name of the Definitions footer: its `#let` in the source.
    Def(String),
    /// Any other link.
    Url(String),
}

/// Rendered text: the text, faces and targets on runs of it (character offsets).
pub(crate) type Rendered = shr::Rendered<Target>;

pub(crate) mod face {
    #[cfg(test)]
    pub use edom_api::shr::face::HEADING;
    pub const TARGET: &str = "helia-target";
}

/// helia's elements: entry links, the meta line's spans, the footer's definitions.
struct Helia;

impl shr::Tags for Helia {
    type Target = Target;

    fn tag(&mut self, e: &Element<'_>) -> Option<Mark<Target>> {
        let span = |target| Some(Mark::new(target, Some(face::TARGET)));
        match e.name() {
            "a" => e
                .attr("data-entry")
                .map(|id| Mark::new(Target::Entry(id.to_owned()), Some(shr::face::LINK))),
            "span" if e.has_class("helia-tag") => span(Target::Tag(e.attr("data-tag")?.to_owned())),
            "span" if e.has_class("helia-status") => {
                span(Target::Status(e.attr("data-status")?.to_owned()))
            }
            "span" if e.has_class("helia-kind") => span(Target::Kind(e.text())),
            "span" if e.has_class("helia-date") => span(Target::Date(e.text())),
            "span" if e.has_class("helia-path") => span(Target::Path(e.text())),
            // An author's name: its inner link to their entry gives way to it.
            "span" if e.has_class("helia-author") => {
                let author = e
                    .find("a", "data-entry")
                    .map_or_else(|| e.text(), str::to_owned);
                Some(Mark::new(Target::Author(author), None).inner(Inner::Replace))
            }
            // A definition of the footer covers what is not followable already.
            "div" if e.has_class("helia-def") => Some(
                Mark::new(Target::Def(e.attr("data-name")?.to_owned()), None).inner(Inner::Fill),
            ),
            _ => None,
        }
    }

    fn url(&mut self, href: &str) -> Target {
        Target::Url(href.to_owned())
    }
}

/// Render `html`.
pub(crate) fn render(html: &str) -> Rendered {
    shr::render(html, &mut Helia)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of each target, with the target.
    fn targets(r: &Rendered) -> Vec<(String, Target)> {
        r.targets
            .iter()
            .map(|(s, e, t)| (r.text.chars().skip(*s).take(e - s).collect(), t.clone()))
            .collect()
    }

    const ENTRY: &str = "<div class=\"helia-page\" data-kind=\"theorem\">\n<article class=\"helia-article\">\n<header class=\"helia-header\" data-entry=\"me-0003\" data-kind=\"theorem\">\n<h2 class=\"helia-heading\"><span class=\"helia-taxon\">Theorem.</span> Uniqueness of units</h2>\n<div class=\"helia-meta\"><span class=\"helia-date\">2026-09-24</span> \u{b7} <span class=\"helia-author\">Ada</span> \u{b7} <span class=\"helia-tags\"><span class=\"helia-tag\" data-tag=\"algebra\">algebra</span></span></div>\n</header>\n<div class=\"helia-body\">\n<p>A monoid (<a class=\"helia-entry-link\" href=\"me-0001.html\" data-entry=\"me-0001\">Monoid</a>) has exactly one unit. See <a class=\"helia-link helia-external\" href=\"https://example.com\">a site</a>.</p>\n<ul>\n<li>one <strong>bold</strong> item</li>\n<li>two <code class=\"helia-raw-inline\">code</code> item</li>\n</ul>\n<p>If <span class=\"helia-math helia-math-inline helia-mathml\"><math><mi>\u{1d452}</mi><mo>=</mo><mi>x</mi></math></span>.</p>\n</div>\n<footer class=\"helia-footer\">\n<div class=\"helia-definitions helia-collapsible\">\n<details>\n<summary class=\"helia-group-summary\"><h3 class=\"helia-heading\">Definitions</h3>\n</summary>\n<div class=\"helia-group-body\">\n<div class=\"helia-def\" data-name=\"unit\" data-kind=\"value\">\n<div class=\"helia-def-head\"><span class=\"helia-def-name\"><code class=\"helia-raw-inline\">unit</code></span> <span class=\"helia-def-kind\" data-kind=\"value\">value</span></div>\n</div>\n</div>\n</details>\n</div>\n</footer>\n</article>\n<div class=\"helia-identity\"><span class=\"helia-id\">me-0003</span> <span class=\"helia-kind\">theorem</span> <span class=\"helia-path\">entries/me-0003.hel</span></div>\n</div>\n";

    // spec: packages/helia#R19
    #[test]
    fn an_entry_renders_as_text_with_targets() {
        let r = render(ENTRY);
        assert_eq!(
            r.text,
            "Theorem. Uniqueness of units\n\n\
             2026-09-24 \u{b7} Ada \u{b7} algebra\n\n\
             A monoid (Monoid) has exactly one unit. See a site.\n\n\
             • one bold item\n\
             • two code item\n\n\
             If \u{1d452}=x.\n\n\
             Definitions\n\n\
             unit value\n\
             me-0003 theorem entries/me-0003.hel"
        );
        assert_eq!(
            targets(&r),
            [
                (
                    "2026-09-24".to_owned(),
                    Target::Date("2026-09-24".to_owned())
                ),
                ("Ada".to_owned(), Target::Author("Ada".to_owned())),
                ("algebra".to_owned(), Target::Tag("algebra".to_owned())),
                ("Monoid".to_owned(), Target::Entry("me-0001".to_owned())),
                (
                    "a site".to_owned(),
                    Target::Url("https://example.com".to_owned())
                ),
                ("unit value".to_owned(), Target::Def("unit".to_owned())),
                ("theorem".to_owned(), Target::Kind("theorem".to_owned())),
                (
                    "entries/me-0003.hel".to_owned(),
                    Target::Path("entries/me-0003.hel".to_owned())
                ),
            ]
        );
        let heading = r.faces.iter().find(|f| f.2 == face::HEADING).unwrap();
        assert_eq!((heading.0, heading.1), (0, 28));
        let at = r.text.find("Monoid)").unwrap();
        let at = r.text[..at].chars().count();
        assert_eq!(r.target_at(at), Some(&Target::Entry("me-0001".to_owned())));
        assert_eq!(r.target_run(at + 2), Some((at, at + 6)));
    }

    // spec: packages/helia#R19
    #[test]
    fn authors_linked_to_their_entry_win_and_markup_is_decoded() {
        let r = render(
            "<p><span class=\"helia-author\"><a data-entry=\"ada\">Ada L.</a></span> &amp; \
             &lt;b&gt; &#955;&#x3bb;<script>x < y</script><svg><g>no</g></svg></p>",
        );
        assert_eq!(r.text, "Ada L. & <b> λλ");
        assert_eq!(
            targets(&r),
            [("Ada L.".to_owned(), Target::Author("ada".to_owned()))]
        );
        let r = render("<pre>a\n  b</pre><ol><li>x</li><li>y<ul><li>z</li></ul></li></ol>");
        assert_eq!(r.text, "a\n  b\n\n1. x\n2. y\n\n  • z");
    }

    /// Only http, https and mailto links open: `file:`, `javascript:` and apps' schemes are
    /// plain text.
    // spec: packages/helia#R64
    #[test]
    fn only_web_and_mail_links_become_url_targets() {
        let html = "<p><a href=\"https://a.test/\">web</a> <a href=\"HTTP://b.test/\">caps</a> \
                    <a href=\"mailto:x@y.test\">mail</a> <a href=\"file:///etc/passwd\">file</a> \
                    <a href=\"javascript://x%0aalert(1)\">js</a> <a href=\"zoommtg://j\">app</a></p>";
        let r = render(html);
        let urls: Vec<String> = targets(&r)
            .into_iter()
            .filter_map(|(_, t)| match t {
                Target::Url(u) => Some(u),
                _ => None,
            })
            .collect();
        assert_eq!(
            urls,
            ["https://a.test/", "HTTP://b.test/", "mailto:x@y.test"]
        );
    }
}
