use super::*;

/// xorshift, so that a failure repeats.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

const SAMPLE: &[u8] = b"From: =?utf-8?q?J=C3=BCrgen?= <j@example.com>\r\n\
To: team: a@b.c, \"Bo, B\" <bo@b.c>;, d@e.f (Dee)\r\n\
Date: Sat, 20 Nov 2021 14:22:01 -0800 (PST)\r\n\
Subject: =?utf-8?b?UXVhcnRl?= =?utf-8?b?cmx5?=\r\n\
\x20report\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
\r\n\
preamble\r\n\
--outer\r\n\
Content-Type: multipart/alternative; boundary=inner\r\n\
\r\n\
--inner\r\n\
Content-Type: text/plain; charset=shift_jis\r\n\
\r\n\
\x82\xa0\r\n\
--inner\r\n\
Content-Type: text/html; charset=iso-8859-1\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
<p>Gr=FC=\r\n=DFe</p>\r\n\
--inner--\r\n\
--outer\r\n\
Content-Type: image/png\r\n\
Content-Disposition: attachment; filename*0*=utf-8''%C3%BC; filename*1=.png\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
iVBORw0K\r\n\
--outer\r\n\
Content-Type: message/rfc822\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
U3ViamVjdDogaW5uZXINCg0KaGk=\r\n\
--outer--\r\n";

/// Everything the viewer asks for.
fn read(raw: &[u8]) {
    let Some(m) = parse(raw) else {
        return;
    };
    let _ = (m.subject(), m.from(), m.to(), m.cc(), m.date(), m.body());
    for part in m.attachments() {
        assert_eq!(part.decoded().len(), part.decoded_len());
        let _ = (part.name(), part.subtype(), part.is_binary());
    }
}

#[test]
fn reads_headers_body_and_attachments() {
    let m = parse(SAMPLE).unwrap();
    assert_eq!(m.subject().unwrap(), "Quarterly report");
    let from = m.from();
    assert_eq!(from[0].name.as_deref(), Some("J\u{fc}rgen"));
    assert_eq!(from[0].address.as_deref(), Some("j@example.com"));
    // Group members are listed, the group name is not.
    let to: Vec<_> = m.to().into_iter().map(|a| (a.name, a.address)).collect();
    let pair = |n: Option<&str>, a: &str| (n.map(str::to_string), Some(a.to_string()));
    assert_eq!(
        to,
        [
            pair(None, "a@b.c"),
            pair(Some("Bo, B"), "bo@b.c"),
            pair(Some("Dee"), "d@e.f")
        ]
    );
    assert_eq!(m.date().unwrap(), "2021-11-20T14:22:01-08:00");
    assert_eq!(m.body(), Body::Html("<p>Gr\u{fc}\u{df}e</p>".to_string()));
    let files = m.attachments();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].name(), Some("\u{fc}.png"));
    assert_eq!(files[0].subtype(), Some("png"));
    assert!(files[0].is_binary());
    assert_eq!(&*files[0].decoded(), b"\x89PNG\r\n");
    assert!(!files[1].is_binary());
}

#[test]
fn not_a_message() {
    assert!(parse(b"").is_none());
    assert!(parse(b"no header, no blank line").is_none());
    assert_eq!(
        parse(b"\r\nbody").unwrap().body(),
        Body::Text("body".to_string())
    );
}

fn text_of(charset: &str, bytes: &[u8]) -> String {
    let mut raw = format!("Content-Type: text/plain; charset={charset}\n\n").into_bytes();
    raw.extend_from_slice(bytes);
    match parse(&raw).unwrap().body() {
        Body::Text(t) | Body::Html(t) => t,
    }
}

#[test]
fn single_byte_and_unicode_charsets() {
    assert_eq!(text_of("windows-1252", b"\x80 \xe9"), "\u{20ac} \u{e9}");
    assert_eq!(text_of("KOI8-R", b"\xc1"), "\u{430}");
    assert_eq!(text_of("utf-16", b"\xfe\xff\0A"), "A");
    assert_eq!(text_of("utf-7", b"Gr+APwA3w-e"), "Gr\u{fc}\u{df}e");
    assert_eq!(text_of("x-unknown", b"a\xff"), "a\u{fffd}");
}

#[cfg(unix)]
#[test]
fn cjk_charsets() {
    assert_eq!(
        text_of("shift_jis", b"\x93\xfa\x96{\x87\x40"),
        "\u{65e5}\u{672c}\u{2460}"
    );
    assert_eq!(text_of("euc-jp", b"\xc6\xfc\xcb\xdc"), "\u{65e5}\u{672c}");
    assert_eq!(
        text_of("iso-2022-jp", b"\x1b$BF|K\\\x1b(B."),
        "\u{65e5}\u{672c}."
    );
    assert_eq!(text_of("euc-kr", b"\xc7\xd1"), "\u{d55c}");
    assert_eq!(text_of("gbk", b"\xd6\xd0\x80"), "\u{4e2d}\u{20ac}");
    assert_eq!(text_of("gb18030", b"\x95\x32\x82\x36"), "\u{20000}");
    assert_eq!(
        text_of("big5", b"\xa4\xa4\x88\x62"),
        "\u{4e2d}\u{ca}\u{304}"
    );
    // A broken pair costs one replacement and keeps the ASCII that follows.
    assert_eq!(text_of("big5", b"\xa4<"), "\u{fffd}<");
}

#[test]
fn truncated_and_flipped_input() {
    for end in 0..=SAMPLE.len() {
        read(&SAMPLE[..end]);
        read(&SAMPLE[end..]);
    }
    let pieces: [&[u8]; 8] = [
        b"--inner",
        b"--outer--",
        b"=?",
        b"\"",
        b"\r\n\r\n",
        b"*0*=",
        b"\x1b$B",
        b"charset=big5",
    ];
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    for _ in 0..20_000 {
        let mut raw = SAMPLE.to_vec();
        for _ in 0..1 + rng.below(8) {
            let at = rng.below(raw.len().max(1));
            match rng.below(4) {
                0 => raw[at] ^= 1 << rng.below(8),
                1 => raw[at] = rng.below(256) as u8,
                2 => {
                    let end = (at + rng.below(60)).min(raw.len());
                    raw.drain(at..end);
                }
                _ => {
                    let piece = pieces[rng.below(pieces.len())];
                    raw.splice(at..at, piece.iter().copied());
                }
            }
        }
        read(&raw);
    }
}

/// Each of these would be quadratic, or overflow the stack, in a naive parser.
#[test]
fn pathological_input_stays_cheap() {
    let repeat = |head: &str, unit: &str, n: usize| format!("{head}{}", unit.repeat(n));
    let mixed = "Content-Type: multipart/mixed; boundary=b\n\n";
    let long = format!(
        "Content-Type: multipart/mixed; boundary={}\n\n--",
        "-".repeat(500_000)
    );
    let mut nested = String::new();
    for i in 0..5_000 {
        nested.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=b{i}\n\n--b{i}\n"
        ));
    }
    let cases = [
        nested,
        repeat("", "Content-Type: message/rfc822\n\n", 50_000),
        repeat(mixed, "--b\n\nx\n", 50_000),
        repeat(mixed, "x --b\n\ny\n", 200_000),
        repeat(&long, "-", 2_000_000),
        repeat("From: ", "a@b.c, ", 100_000),
        repeat("From: ", "\"", 300_000),
        repeat("From: ", "\\\"", 300_000),
        repeat("From: ", "=?utf-8?q?a?= ", 50_000),
        repeat("From: ", "(", 500_000),
        repeat("Subject: ", "=?x?q?", 150_000),
        repeat("Subject: ", "\n =?gbk?q?=D6=D0?=", 30_000),
        repeat("Date: ", "(", 500_000),
        repeat("Content-Type: a/b", "; x*1*=%41", 100_000),
        repeat("Content-Type: a/b; ", "n*0*=a''b; ", 50_000),
        repeat("", "X: y\n", 200_000),
        repeat("", "no colon\n ", 200_000),
    ];
    for (i, case) in cases.iter().enumerate() {
        let start = std::time::Instant::now();
        read(case.as_bytes());
        let took = start.elapsed();
        // Generous: a debug build on a busy machine.
        assert!(took.as_secs() < 20, "case {i} took {took:?}");
    }
}
