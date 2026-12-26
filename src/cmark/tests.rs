use super::*;

fn events(src: &str) -> Vec<Event> {
    let mut o = Options::empty();
    o.insert(Options::ENABLE_TABLES);
    o.insert(Options::ENABLE_STRIKETHROUGH);
    Parser::new_ext(src, o).collect()
}

/// A terse rendering: tags open with their name, text stands in quotes.
fn shape(src: &str) -> String {
    let words: Vec<String> = events(src)
        .into_iter()
        .map(|e| match e {
            Event::Start(Tag::Link { dest_url }) => format!("a={dest_url}"),
            Event::Start(t) => format!("{t:?}").replace("(())", ""),
            Event::End(_) => "/".into(),
            Event::Text(t) => format!("{t:?}"),
            Event::Code(t) => format!("`{t}`"),
            Event::Html(_) | Event::InlineHtml(_) => "html".into(),
            e => format!("{e:?}"),
        })
        .collect();
    words.join(" ")
}

#[test]
fn blocks() {
    assert_eq!(shape("a\nb"), r#"Paragraph "a" SoftBreak "b" /"#);
    assert_eq!(shape("T\n==="), r#"Heading { level: H1 } "T" /"#);
    assert_eq!(shape("## T ##"), r#"Heading { level: H2 } "T" /"#);
    assert_eq!(
        shape("> a\nb"),
        r#"BlockQuote Paragraph "a" SoftBreak "b" / /"#
    );
    assert_eq!(shape("- a\n- b"), r#"List Item "a" / Item "b" / /"#);
    assert_eq!(
        shape("- a\n\n- b"),
        r#"List Item Paragraph "a" / / Item Paragraph "b" / / /"#
    );
    assert_eq!(shape("```\nx\n\ny\n```"), r#"CodeBlock "x\n\ny\n" /"#);
    assert_eq!(shape("    x\n\n"), r#"CodeBlock "x\n" /"#);
    assert_eq!(shape("***"), "Rule");
    assert_eq!(
        shape("<div>\nx\n\ny"),
        r#"HtmlBlock html html / Paragraph "y" /"#
    );
}

#[test]
fn inlines() {
    assert_eq!(
        shape("*a **b** ~~c~~*"),
        r#"Paragraph Emphasis "a " Strong "b" / " " Strikethrough "c" / / /"#
    );
    assert_eq!(shape("a_b_c"), r#"Paragraph "a_b_c" /"#);
    assert_eq!(shape("`` a`b ``"), "Paragraph `a`b` /");
    assert_eq!(
        shape("a  \nb\\\nc"),
        r#"Paragraph "a" HardBreak "b" HardBreak "c" /"#
    );
    assert_eq!(
        shape("&amp; &#65; &nope; \\*"),
        r#"Paragraph "& A &nope; *" /"#
    );
    assert_eq!(shape("a <br> b"), r#"Paragraph "a " html " b" /"#);
}

#[test]
fn links() {
    assert_eq!(
        shape("[*a*](/u \"t\")"),
        r#"Paragraph a=/u Emphasis "a" / / /"#
    );
    assert_eq!(
        shape("[x] [y][X] [x][]\n\n[x]: </u v>"),
        r#"Paragraph a=/u v "x" / " " a=/u v "y" / " " a=/u v "x" / /"#
    );
    assert_eq!(
        shape("<http://e.com>"),
        r#"Paragraph a=http://e.com "http://e.com" / /"#
    );
    assert_eq!(shape("![a](/i)"), r#"Paragraph Image "a" / /"#);
    // links do not nest, and emphasis does not reach across one
    assert_eq!(
        shape("[a [b](/b)](/a)"),
        r#"Paragraph "[a " a=/b "b" / "](/a)" /"#
    );
    assert_eq!(shape("*[a*](/u)"), r#"Paragraph "*" a=/u "a*" / /"#);
}

#[test]
fn tables() {
    assert_eq!(
        shape("|a|b\\||\n|-|:-:|\n|1|\n\nz"),
        concat!(
            r#"Table TableHead TableCell "a" / TableCell "b|" / / "#,
            r#"TableRow TableCell "1" / TableCell / / / Paragraph "z" /"#
        )
    );
    assert_eq!(shape("a|b\n-|"), r#"Paragraph "a|b" SoftBreak "-|" /"#);
}

/// Tiny generator, so that the inputs are the same on every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// Every start has its end, in order.
fn balanced(src: &str) {
    let mut depth = 0i64;
    for e in events(src) {
        match e {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        assert!(depth >= 0, "{src:?}");
    }
    assert_eq!(depth, 0, "{src:?}");
}

#[test]
fn damaged_input() {
    let seed = "# T\n\n> - [a](<u> \"t\") *b* **c** ~~d~~\n> \t`e` <!-- f --> &amp; \u{e9}\u{20ac}\n\n\
                | h | i |\n|---|--:|\n| j \\| k |\n\n```x\ny\n```\n1. ![z][r]\n\n[r]: /s 'u'\n<pre>\n";
    for cut in 0..=seed.len() {
        balanced(&String::from_utf8_lossy(&seed.as_bytes()[..cut]));
    }
    let mut r = Rng(0x1234_5678_9abc_def1);
    for _ in 0..20_000 {
        let mut b = seed.as_bytes().to_vec();
        for _ in 0..1 + r.below(6) {
            let at = r.below(b.len());
            match r.below(3) {
                0 => b[at] ^= 1 << r.below(8),
                1 => {
                    b.remove(at);
                }
                _ => {
                    let c = b[r.below(b.len())];
                    b.insert(at, c);
                }
            }
        }
        balanced(&String::from_utf8_lossy(&b));
    }
}

/// Inputs that make a naive parser quadratic or recursive. Large enough that
/// anything worse than linear does not finish.
#[test]
fn hostile_input() {
    let many = |s: &str| s.repeat(200_000 / s.len());
    let nest = |open: &str, mid: &str, close: &str| {
        let n = 100_000 / (open.len() + close.len());
        format!("{}{mid}{}", open.repeat(n), close.repeat(n))
    };
    let mut cases: Vec<String> = [
        "[",
        "]",
        "![",
        "*a ",
        "a* ",
        "_a ",
        "~~a ",
        "~a ",
        "*a_ ",
        "**a* ",
        "` ",
        "`a``",
        "<",
        "<a ",
        "<a b='",
        "<a b=\"<a c='",
        "<!--",
        "<?",
        "<!a ",
        "<![CDATA[",
        "[a](",
        "[a](<",
        "[a](b \"",
        "[a](b (",
        "[a](((",
        "[](x",
        "[a][",
        "> ",
        ">",
        "- ",
        "* a\n",
        "1. ",
        "&",
        "&#1",
        "\\",
        "|",
        "a|",
        "<http:",
        "<a@",
        "[a]: b \"\n",
        "[a]: b\n",
        "===\n",
        "-|\n",
        "[a]:b\n-|\n",
    ]
    .iter()
    .map(|s| many(s))
    .collect();
    cases.push(nest("[", "a", "]"));
    cases.push(nest("![*", "a", "*](u)"));
    cases.push(nest("*a ", "b", " c*"));
    cases.push(nest("> ", "a", ""));
    cases.push(nest("- ", "a", ""));
    // deep containers, then many lines that each have to be matched against them
    cases.push("> ".repeat(20_000) + &"\n> > a".repeat(10_000));
    cases.push("- * ".repeat(1_000) + "a\n" + &"\n".repeat(50_000));
    // a wide table with short rows, and one long definition used often
    cases.push("|".repeat(30_000) + "\n" + &"|-".repeat(29_999) + "|\n" + &"x\n".repeat(30_000));
    cases.push(format!(
        "[a]: {}\n\n{}",
        "u".repeat(500_000),
        "[a]".repeat(100_000)
    ));
    for c in &cases {
        let t = std::time::Instant::now();
        balanced(c);
        assert!(
            t.elapsed().as_secs() < 10,
            "slow: {:?}... {:?}",
            &c[..20],
            t.elapsed()
        );
    }
}
