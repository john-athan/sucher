use super::*;

/// The tree as one line: `tag(children)`, text quoted, `!` for a comment.
fn show(node: &Node) -> String {
    let kids = || node.children.iter().map(show).collect::<Vec<_>>().join(" ");
    match &node.data {
        NodeData::Document => kids(),
        NodeData::Text(t) => format!("{t:?}"),
        NodeData::Comment => "!".to_string(),
        NodeData::Element { name, .. } if node.children.is_empty() => name.clone(),
        NodeData::Element { name, .. } => format!("{name}({})", kids()),
    }
}

/// The body's children, shown.
fn body(html: &str) -> String {
    let dom = parse(html);
    let root = dom.children.iter().find(|n| !n.children.is_empty());
    let body = root.and_then(|r| r.children.last());
    body.map(|b| b.children.iter().map(show).collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

fn first_attr(html: &str) -> String {
    fn find(n: &Node) -> Option<String> {
        if let NodeData::Element { attrs, .. } = &n.data
            && let Some(a) = attrs.first()
        {
            return Some(a.value.clone());
        }
        n.children.iter().find_map(find)
    }
    find(&parse(html)).unwrap_or_default()
}

#[test]
fn implied_tags_and_end_tags() {
    assert_eq!(show(&parse("x")), "html(head body(\"x\"))");
    assert_eq!(
        body("<p>a<p>b<ul><li>c<li>d</ul>"),
        "p(\"a\") p(\"b\") ul(li(\"c\") li(\"d\"))"
    );
    assert_eq!(body("<h1>a<h2>b</h1>c"), "h1(\"a\") h2(\"b\") \"c\"");
    assert_eq!(body("a</p></br>"), "\"a\" p br");
}

#[test]
fn tables_get_tbody_and_foster_stray_content() {
    assert_eq!(
        body("<!DOCTYPE html><table><tr><td>a</table>"),
        "table(tbody(tr(td(\"a\"))))"
    );
    assert_eq!(
        body("<table>x<b>y</b><tr><td>z</table>"),
        "\"x\" b(\"y\") table(tbody(tr(td(\"z\"))))"
    );
    // Only a document with a doctype closes the paragraph before a table.
    assert_eq!(body("<p><table></table>"), "p(table)");
    assert_eq!(body("<!DOCTYPE html><p><table></table>"), "p table");
}

#[test]
fn misnested_formatting() {
    assert_eq!(body("<b>1<i>2</b>3</i>"), "b(\"1\" i(\"2\")) i(\"3\")");
    assert_eq!(body("<b>1<p>2</b>3</p>"), "b(\"1\") p(b(\"2\") \"3\")");
    assert_eq!(body("<p><b>a</p>b"), "p(b(\"a\")) b(\"b\")");
    assert_eq!(body("<a>1<a>2"), "a(\"1\") a(\"2\")");
}

#[test]
fn raw_text_and_rcdata() {
    assert_eq!(
        body("<textarea>\n<b>&amp;</textarea>"),
        "textarea(\"<b>&\")"
    );
    assert_eq!(body("<xmp><b>&amp;</xmp>"), "xmp(\"<b>&amp;\")");
    assert_eq!(
        body("a<script><!--<script></script>--></script>b"),
        "\"a\" script(\"<!--<script></script>-->\") \"b\""
    );
    assert_eq!(body("<pre>\nx</pre>"), "pre(\"x\")");
    assert_eq!(
        body("<plaintext></plaintext>"),
        "plaintext(\"</plaintext>\")"
    );
}

#[test]
fn comments_end_where_the_standard_says() {
    for c in [
        "<!---->",
        "<!-->",
        "<!--->",
        "<!--a--!>",
        "<!----->",
        "<?x>",
        "</ x>",
    ] {
        assert_eq!(body(&format!("<p>{c}z")), "p(! \"z\")", "{c}");
    }
}

#[test]
fn foreign_content() {
    assert_eq!(
        body("<svg><![CDATA[<a>]]><g/><p>x"),
        "svg(\"<a>\" g) p(\"x\")"
    );
    assert_eq!(first_attr("<math xlink:href=u>"), "u");
    assert_eq!(body("<template><tr><td>x</td></tr></template>y"), "\"y\"");
}

#[test]
fn character_references() {
    assert_eq!(
        body("&amp;&lt&notit;&notin;&#x41;&#128;&#0;&#xD800;&bogus;&;&#;&"),
        "\"&<\u{ac}it;\u{2209}A\u{20ac}\u{fffd}\u{fffd}&bogus;&;&#;&\""
    );
    assert_eq!(body("&acE;"), "\"\u{223e}\\u{333}\"");
    assert_eq!(
        first_attr("<a href='?a=1&copy=2&ampx&amp;y'>"),
        "?a=1&copy=2&ampx&y"
    );
    assert_eq!(first_attr("<a href=A href=B>"), "A");
}

#[test]
fn newlines_nul_and_bom() {
    assert_eq!(body("\u{feff}a\r\nb\rc\0d"), "\"a\\nb\\ncd\"");
}

fn depth_and_count(dom: &Node) -> (usize, usize) {
    let (mut deepest, mut count) = (0, 0);
    let mut stack = vec![(dom, 0)];
    while let Some((n, d)) = stack.pop() {
        deepest = deepest.max(d);
        count += 1;
        stack.extend(n.children.iter().map(|c| (c, d + 1)));
    }
    (deepest, count)
}

#[test]
fn pathological_nesting_is_bounded() {
    let n = 100_000;
    for unit in [
        "<div>",
        "<span>",
        "<b>",
        "<a>",
        "<ul><li>",
        "<table><tr><td>",
        "<blockquote>",
        "<svg>",
        "<math><mi>",
        "<template>",
        "<b><p>",
        "<b><div></b>",
        "<a><div></a>",
        "<i><b><div></i></b>",
        "<p><font color=a>",
        "<table><b>",
        "<nobr><div>",
        "<frameset>",
        "<select><option>",
        "<ruby><rt>",
    ] {
        let (depth, _) = depth_and_count(&parse(&unit.repeat(n)));
        assert!(depth <= MAX_TREE_DEPTH, "{unit}: depth {depth}");
    }
}

#[test]
fn reopened_formatting_cannot_multiply() {
    // 100 unclosed formatting elements, re-created by each of 20 000 paragraphs.
    let open: String = (0..100).map(|i| format!("<b id={i}>")).collect();
    let html = format!("<p>{open}{}", "</p><p>x".repeat(20_000));
    let (_, count) = depth_and_count(&parse(&html));
    assert!(
        count < html.len(),
        "{count} nodes from {} bytes",
        html.len()
    );
    // One long attribute must not be copied without end either.
    let html = format!(
        "<p><a href={}>{}",
        "u".repeat(100_000),
        "</p><p>x".repeat(20_000)
    );
    let mut bytes = 0;
    let mut stack = vec![parse(&html)];
    while let Some(n) = stack.pop() {
        if let NodeData::Element { attrs, .. } = &n.data {
            bytes += attrs.iter().map(|a| a.value.len()).sum::<usize>();
        }
        stack.extend(n.children);
    }
    assert!(bytes < 3 * html.len() + (2 << 20), "{bytes}");
}

#[test]
fn many_attributes_are_not_quadratic() {
    let attrs: String = (0..200_000).map(|i| format!(" a{i}")).collect();
    parse(&format!("<b{attrs}>x<body{attrs}><body{attrs}>"));
}

/// Truncated and bit-flipped input must yield a tree, never a panic.
#[test]
fn damaged_input() {
    let base = "<!DOCTYPE html><html><head><title>t&amp;</title><style>a{}</style></head><body>\
        <table><caption>c</caption><colgroup><col></colgroup><tr><th>h<td><b><i>x</b></i></table>\
        <a href=\"u&copy\"><p>q</a><svg><![CDATA[z]]><foreignObject><p></svg><math><mi></math>\
        <script><!--<script></script>--></script><template><tr></template><select><option>\
        <frameset><form><li></form><!--c--><?pi></x y='1'>\r\n";
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for cut in 0..base.len() {
        parse(&base[..cut]);
    }
    for _ in 0..20_000 {
        let mut b = base.repeat(1 + next(2)).into_bytes();
        for _ in 0..1 + next(20) {
            let at = next(b.len());
            match next(3) {
                0 => b[at] ^= 1 << next(8),
                1 => {
                    b.remove(at);
                }
                _ => {
                    let from = next(b.len());
                    let piece = b[from..(from + 1 + next(30)).min(b.len())].to_vec();
                    b.splice(at..at, piece);
                }
            }
        }
        parse(&String::from_utf8_lossy(&b));
    }
}
