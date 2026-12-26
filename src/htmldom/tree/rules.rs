// One function per insertion mode. A mode that hands a token to another calls it
// directly; `Outcome::Reprocess` switches modes first.

use super::super::tokenizer::RawKind;
use super::{Builder, Mode, Next, Ns, Outcome, Scope, Split, Tag, Token};
use super::{is_cursory_implied_end, is_heading, is_special, is_thorough_implied_end};

fn start(tag: &Tag) -> &str {
    if tag.end { "" } else { &tag.name }
}

fn end(tag: &Tag) -> &str {
    if tag.end { &tag.name } else { "" }
}

use Outcome::Done;

impl Builder {
    pub(super) fn step(&mut self, mode: Mode, token: Token) -> Outcome {
        match mode {
            Mode::Initial => self.initial(token),
            Mode::BeforeHtml => self.before_html(token),
            Mode::BeforeHead => self.before_head(token),
            Mode::InHead => self.in_head(token),
            Mode::AfterHead => self.after_head(token),
            Mode::InBody => self.in_body(token),
            Mode::Text => self.text_mode(token),
            Mode::InTable => self.in_table(token),
            Mode::InTableText => self.in_table_text(token),
            Mode::InCaption => self.in_caption(token),
            Mode::InColumnGroup => self.in_column_group(token),
            Mode::InTableBody => self.in_table_body(token),
            Mode::InRow => self.in_row(token),
            Mode::InCell => self.in_cell(token),
            Mode::InTemplate => self.in_template(token),
            Mode::AfterBody => self.after_body(token),
            Mode::InFrameset => self.in_frameset(token),
            Mode::AfterFrameset => self.after_frameset(token),
            Mode::AfterAfterBody => self.after_after_body(token),
            Mode::AfterAfterFrameset => self.after_after_frameset(token),
        }
    }

    fn initial(&mut self, token: Token) -> Outcome {
        match token {
            Token::Text(Split::Unsplit, s) => Outcome::SplitSpace(s),
            Token::Text(Split::Space, _) => Done,
            Token::Comment => self.comment_under(super::DOCUMENT),
            token => {
                // No doctype.
                self.quirks = true;
                Outcome::Reprocess(Mode::BeforeHtml, token)
            }
        }
    }

    fn before_html(&mut self, token: Token) -> Outcome {
        match token {
            Token::Comment => return self.comment_under(super::DOCUMENT),
            Token::Text(Split::Unsplit, s) => return Outcome::SplitSpace(s),
            Token::Text(Split::Space, _) => return Done,
            Token::Tag(t) if start(&t) == "html" => {
                self.create_root(t.attrs);
                self.mode = Mode::BeforeHead;
                return Done;
            }
            Token::Tag(ref t) if t.end && !matches!(end(t), "head" | "body" | "html" | "br") => {
                return Done;
            }
            _ => {}
        }
        self.create_root(Vec::new());
        Outcome::Reprocess(Mode::BeforeHead, token)
    }

    fn before_head(&mut self, token: Token) -> Outcome {
        match token {
            Token::Text(Split::Unsplit, s) => return Outcome::SplitSpace(s),
            Token::Text(Split::Space, _) => return Done,
            Token::Comment => return self.comment(),
            Token::Tag(ref t) if start(t) == "html" => return self.step(Mode::InBody, token),
            Token::Tag(t) if start(&t) == "head" => {
                self.head = Some(self.insert_tag(t));
                self.mode = Mode::InHead;
                return Done;
            }
            Token::Tag(ref t) if t.end && !matches!(end(t), "head" | "body" | "html" | "br") => {
                return Done;
            }
            _ => {}
        }
        self.head = Some(self.insert_implied("head"));
        Outcome::Reprocess(Mode::InHead, token)
    }

    fn in_head(&mut self, token: Token) -> Outcome {
        match token {
            Token::Text(Split::Unsplit, s) => return Outcome::SplitSpace(s),
            Token::Text(Split::Space, s) => return self.insert_text(s),
            Token::Comment => return self.comment(),
            Token::Tag(t) if !t.end => match t.name.as_str() {
                "html" => return self.step(Mode::InBody, Token::Tag(t)),
                "base" | "basefont" | "bgsound" | "link" | "meta" => {
                    self.insert_void(t);
                    return Done;
                }
                "title" => return self.raw_text(t, RawKind::Rcdata),
                "noframes" | "style" | "noscript" => return self.raw_text(t, RawKind::Rawtext),
                "script" => return self.raw_text(t, RawKind::Script),
                "template" => {
                    self.push_marker();
                    self.frameset_ok = false;
                    self.mode = Mode::InTemplate;
                    self.template_modes.push(Mode::InTemplate);
                    self.insert_tag(t);
                    return Done;
                }
                "head" => return Done,
                _ => return self.leave_head(Token::Tag(t)),
            },
            Token::Tag(t) => match t.name.as_str() {
                "head" => {
                    self.pop();
                    self.mode = Mode::AfterHead;
                    return Done;
                }
                "template" => {
                    if self.has_open("template") {
                        self.implied_end(is_thorough_implied_end);
                        self.end_template();
                    }
                    return Done;
                }
                "body" | "html" | "br" => return self.leave_head(Token::Tag(t)),
                _ => return Done,
            },
            _ => {}
        }
        self.leave_head(token)
    }

    fn leave_head(&mut self, token: Token) -> Outcome {
        self.pop();
        Outcome::Reprocess(Mode::AfterHead, token)
    }

    fn after_head(&mut self, token: Token) -> Outcome {
        match token {
            Token::Text(Split::Unsplit, s) => return Outcome::SplitSpace(s),
            Token::Text(Split::Space, s) => return self.insert_text(s),
            Token::Comment => return self.comment(),
            Token::Tag(t) if !t.end => match t.name.as_str() {
                "html" => return self.step(Mode::InBody, Token::Tag(t)),
                "body" => {
                    self.insert_tag(t);
                    self.frameset_ok = false;
                    self.mode = Mode::InBody;
                    return Done;
                }
                "frameset" => {
                    self.insert_tag(t);
                    self.mode = Mode::InFrameset;
                    return Done;
                }
                "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                | "style" | "template" | "title" => {
                    let Some(head) = self.head else { return Done };
                    self.open.push(head);
                    let outcome = self.step(Mode::InHead, Token::Tag(t));
                    if let Some(i) = self.open.iter().rposition(|&id| id == head) {
                        self.open.remove(i);
                    }
                    return outcome;
                }
                "head" => return Done,
                _ => return self.imply_body(Token::Tag(t)),
            },
            Token::Tag(t) => match t.name.as_str() {
                "template" => return self.step(Mode::InHead, Token::Tag(t)),
                "body" | "html" | "br" => return self.imply_body(Token::Tag(t)),
                _ => return Done,
            },
            _ => {}
        }
        self.imply_body(token)
    }

    fn imply_body(&mut self, token: Token) -> Outcome {
        self.insert_implied("body");
        Outcome::Reprocess(Mode::InBody, token)
    }

    fn in_body(&mut self, token: Token) -> Outcome {
        match token {
            Token::Null => Done,
            Token::Text(_, s) => {
                self.reconstruct();
                if s.bytes().any(|b| !b.is_ascii_whitespace()) {
                    self.frameset_ok = false;
                }
                self.insert_text(s)
            }
            Token::Comment => self.comment(),
            Token::Eof => {
                if !self.template_modes.is_empty() {
                    self.step(Mode::InTemplate, Token::Eof)
                } else {
                    Done
                }
            }
            Token::Tag(t) if t.end => self.in_body_end(t),
            Token::Tag(t) => self.in_body_start(t),
        }
    }

    fn body(&self) -> Option<usize> {
        self.open.get(1).copied().filter(|&id| self.is(id, "body"))
    }

    fn in_body_start(&mut self, mut tag: Tag) -> Outcome {
        match tag.name.as_str() {
            "html" => {
                if !self.has_open("template")
                    && let Some(&root) = self.open.first()
                {
                    self.merge_attrs(root, tag.attrs);
                }
            }
            "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script" | "style"
            | "template" | "title" => return self.step(Mode::InHead, Token::Tag(tag)),
            "body" => {
                if let Some(body) = self.body()
                    && !self.has_open("template")
                {
                    self.frameset_ok = false;
                    self.merge_attrs(body, tag.attrs);
                }
            }
            "frameset" => {
                if self.frameset_ok
                    && let Some(body) = self.body()
                {
                    self.detach(body);
                    self.open.truncate(1);
                    self.insert_tag(tag);
                    self.mode = Mode::InFrameset;
                }
            }
            "address" | "article" | "aside" | "blockquote" | "center" | "details" | "dialog"
            | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer" | "header"
            | "hgroup" | "main" | "nav" | "ol" | "p" | "search" | "section" | "summary" | "ul"
            | "menu" => {
                self.close_p_in_button_scope();
                self.insert_tag(tag);
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.close_p_in_button_scope();
                if is_heading(self.html_name(self.current())) {
                    self.pop();
                }
                self.insert_tag(tag);
            }
            "pre" | "listing" => {
                self.close_p_in_button_scope();
                self.insert_tag(tag);
                self.ignore_lf = true;
                self.frameset_ok = false;
            }
            "form" => {
                let in_template = self.has_open("template");
                if self.form.is_none() || in_template {
                    self.close_p_in_button_scope();
                    let id = self.insert_tag(tag);
                    if !in_template {
                        self.form = Some(id);
                    }
                }
            }
            "li" | "dd" | "dt" => {
                self.frameset_ok = false;
                let list = tag.name == "li";
                let mut close = None;
                for &id in self.open.iter().rev() {
                    let name = self.html_name(id);
                    if if list {
                        name == "li"
                    } else {
                        name == "dd" || name == "dt"
                    } {
                        close = Some(name.to_string());
                        break;
                    }
                    if is_special(name) && !matches!(name, "address" | "div" | "p") {
                        break;
                    }
                }
                if let Some(name) = close {
                    self.implied_end_except(&name);
                    self.pop_until(&name);
                }
                self.close_p_in_button_scope();
                self.insert_tag(tag);
            }
            "plaintext" => {
                self.close_p_in_button_scope();
                self.insert_tag(tag);
                return Outcome::Switch(Next::Plaintext);
            }
            "button" => {
                if self.in_scope(Scope::Default, "button") {
                    self.close("button");
                }
                self.reconstruct();
                self.insert_tag(tag);
                self.frameset_ok = false;
            }
            "a" => {
                if let Some(i) = self.find_formatting(|f| f.name == "a")
                    && let Some(old) = self.formatting[i].as_ref().map(|f| f.id)
                {
                    self.adoption("a");
                    if let Some(i) = self.formatting_index(old) {
                        self.formatting.remove(i);
                    }
                    if let Some(i) = self.open.iter().rposition(|&id| id == old) {
                        self.open.remove(i);
                    }
                }
                self.reconstruct();
                self.insert_formatting(tag);
            }
            "b" | "big" | "code" | "em" | "font" | "i" | "s" | "small" | "strike" | "strong"
            | "tt" | "u" => {
                self.reconstruct();
                self.insert_formatting(tag);
            }
            "nobr" => {
                self.reconstruct();
                if self.in_scope(Scope::Default, "nobr") {
                    self.adoption("nobr");
                    self.reconstruct();
                }
                self.insert_formatting(tag);
            }
            "applet" | "marquee" | "object" => {
                self.reconstruct();
                self.insert_tag(tag);
                self.push_marker();
                self.frameset_ok = false;
            }
            "table" => {
                if !self.quirks {
                    self.close_p_in_button_scope();
                }
                self.insert_tag(tag);
                self.frameset_ok = false;
                self.mode = Mode::InTable;
            }
            "area" | "br" | "embed" | "img" | "keygen" | "wbr" => return self.void_in_body(tag),
            "image" => {
                tag.name = "img".to_string();
                return self.void_in_body(tag);
            }
            "input" => {
                if self.in_scope(Scope::Default, "select") {
                    self.pop_until("select");
                }
                let hidden = is_hidden(&tag);
                self.reconstruct();
                self.insert_void(tag);
                if !hidden {
                    self.frameset_ok = false;
                }
            }
            "param" | "source" | "track" => {
                self.insert_void(tag);
            }
            "hr" => {
                self.close_p_in_button_scope();
                if self.in_scope(Scope::Default, "select") {
                    self.implied_end(is_cursory_implied_end);
                }
                self.insert_void(tag);
                self.frameset_ok = false;
            }
            "textarea" => {
                self.ignore_lf = true;
                self.frameset_ok = false;
                return self.raw_text(tag, RawKind::Rcdata);
            }
            "xmp" => {
                self.close_p_in_button_scope();
                self.reconstruct();
                self.frameset_ok = false;
                return self.raw_text(tag, RawKind::Rawtext);
            }
            "iframe" => {
                self.frameset_ok = false;
                return self.raw_text(tag, RawKind::Rawtext);
            }
            "noembed" | "noscript" => return self.raw_text(tag, RawKind::Rawtext),
            "select" => {
                if self.in_scope(Scope::Default, "select") {
                    self.pop_until("select");
                } else {
                    self.reconstruct();
                    self.insert_tag(tag);
                    self.frameset_ok = false;
                }
            }
            "option" | "optgroup" => {
                if self.in_scope(Scope::Default, "select") {
                    if tag.name == "option" {
                        self.implied_end_except("optgroup");
                    } else {
                        self.implied_end(is_cursory_implied_end);
                    }
                } else if self.current_is("option") {
                    self.pop();
                }
                self.reconstruct();
                self.insert_tag(tag);
            }
            "rb" | "rtc" => {
                if self.in_scope(Scope::Default, "ruby") {
                    self.implied_end(is_cursory_implied_end);
                }
                self.insert_tag(tag);
            }
            "rp" | "rt" => {
                if self.in_scope(Scope::Default, "ruby") {
                    self.implied_end_except("rtc");
                }
                self.insert_tag(tag);
            }
            "math" => {
                self.reconstruct();
                return self.enter_foreign(Ns::Math, tag);
            }
            "svg" => {
                self.reconstruct();
                return self.enter_foreign(Ns::Svg, tag);
            }
            "caption" | "col" | "colgroup" | "frame" | "head" | "tbody" | "td" | "tfoot" | "th"
            | "thead" | "tr" => {}
            _ => {
                self.reconstruct();
                self.insert_tag(tag);
            }
        }
        Done
    }

    fn void_in_body(&mut self, tag: Tag) -> Outcome {
        self.reconstruct();
        self.insert_void(tag);
        self.frameset_ok = false;
        Done
    }

    fn in_body_end(&mut self, mut tag: Tag) -> Outcome {
        match tag.name.as_str() {
            "template" => return self.step(Mode::InHead, Token::Tag(tag)),
            "body" => {
                if self.in_scope(Scope::Default, "body") {
                    self.mode = Mode::AfterBody;
                }
            }
            "html" => {
                if self.in_scope(Scope::Default, "body") {
                    return Outcome::Reprocess(Mode::AfterBody, Token::Tag(tag));
                }
            }
            "address" | "article" | "aside" | "blockquote" | "button" | "center" | "details"
            | "dialog" | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer"
            | "header" | "hgroup" | "listing" | "main" | "menu" | "nav" | "ol" | "pre"
            | "search" | "section" | "select" | "summary" | "ul" => {
                if self.in_scope(Scope::Default, &tag.name) {
                    self.close(&tag.name);
                }
            }
            "form" => {
                if !self.has_open("template") {
                    if let Some(form) = self.form.take()
                        && self.in_scope_where(Scope::Default, |id| id == form)
                    {
                        self.implied_end(is_cursory_implied_end);
                        if let Some(i) = self.open.iter().rposition(|&id| id == form) {
                            self.open.remove(i);
                        }
                    }
                } else if self.in_scope(Scope::Default, "form") {
                    self.close("form");
                }
            }
            "p" => {
                if !self.in_scope(Scope::Button, "p") {
                    self.insert_implied("p");
                }
                self.close_p();
            }
            "li" | "dd" | "dt" => {
                let scope = if tag.name == "li" {
                    Scope::ListItem
                } else {
                    Scope::Default
                };
                if self.in_scope(scope, &tag.name) {
                    self.implied_end_except(&tag.name);
                    self.pop_until(&tag.name);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if self.in_scope_where(Scope::Default, |id| is_heading(self.html_name(id))) {
                    self.implied_end(is_cursory_implied_end);
                    self.pop_until_where(is_heading);
                }
            }
            "a" | "b" | "big" | "code" | "em" | "font" | "i" | "nobr" | "s" | "small"
            | "strike" | "strong" | "tt" | "u" => self.adoption(&tag.name),
            "applet" | "marquee" | "object" => {
                if self.in_scope(Scope::Default, &tag.name) {
                    self.close(&tag.name);
                    self.clear_formatting_to_marker();
                }
            }
            // `</br>` counts as `<br>`.
            "br" => {
                tag.end = false;
                tag.attrs = Vec::new();
                return self.step(Mode::InBody, Token::Tag(tag));
            }
            _ => self.any_other_end_tag(&tag.name),
        }
        Done
    }

    fn text_mode(&mut self, token: Token) -> Outcome {
        match token {
            Token::Text(_, s) => self.insert_text(s),
            Token::Eof => {
                self.pop();
                Outcome::Reprocess(self.orig_mode, Token::Eof)
            }
            _ => {
                self.pop();
                self.mode = self.orig_mode;
                Done
            }
        }
    }

    /// Content a table may not hold goes before it, by the body rules.
    fn fostered(&mut self, token: Token) -> Outcome {
        self.foster = true;
        let outcome = self.step(Mode::InBody, token);
        self.foster = false;
        outcome
    }

    fn in_table(&mut self, token: Token) -> Outcome {
        match token {
            Token::Null | Token::Text(..) => {
                if matches!(
                    self.html_name(self.current()),
                    "table" | "tbody" | "tfoot" | "thead" | "tr"
                ) {
                    self.orig_mode = self.mode;
                    Outcome::Reprocess(Mode::InTableText, token)
                } else {
                    self.fostered(token)
                }
            }
            Token::Comment => self.comment(),
            Token::Eof => self.step(Mode::InBody, Token::Eof),
            Token::Tag(t) if !t.end => match t.name.as_str() {
                "caption" => {
                    self.clear_to_table();
                    self.push_marker();
                    self.insert_tag(t);
                    self.mode = Mode::InCaption;
                    Done
                }
                "colgroup" => {
                    self.clear_to_table();
                    self.insert_tag(t);
                    self.mode = Mode::InColumnGroup;
                    Done
                }
                "col" => {
                    self.clear_to_table();
                    self.insert_implied("colgroup");
                    Outcome::Reprocess(Mode::InColumnGroup, Token::Tag(t))
                }
                "tbody" | "tfoot" | "thead" => {
                    self.clear_to_table();
                    self.insert_tag(t);
                    self.mode = Mode::InTableBody;
                    Done
                }
                "td" | "th" | "tr" => {
                    self.clear_to_table();
                    self.insert_implied("tbody");
                    Outcome::Reprocess(Mode::InTableBody, Token::Tag(t))
                }
                "table" => {
                    if self.in_scope(Scope::Table, "table") {
                        self.pop_until("table");
                        Outcome::Reprocess(self.reset_mode(), Token::Tag(t))
                    } else {
                        Done
                    }
                }
                "style" | "script" | "template" => self.step(Mode::InHead, Token::Tag(t)),
                "input" if is_hidden(&t) => {
                    self.insert_void(t);
                    Done
                }
                "form" => {
                    if !self.has_open("template") && self.form.is_none() {
                        self.form = Some(self.insert_void(t));
                    }
                    Done
                }
                _ => self.fostered(Token::Tag(t)),
            },
            Token::Tag(t) => match t.name.as_str() {
                "table" => {
                    if self.in_scope(Scope::Table, "table") {
                        self.pop_until("table");
                        self.mode = self.reset_mode();
                    }
                    Done
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot"
                | "th" | "thead" | "tr" => Done,
                "template" => self.step(Mode::InHead, Token::Tag(t)),
                _ => self.fostered(Token::Tag(t)),
            },
        }
    }

    fn in_table_text(&mut self, token: Token) -> Outcome {
        match token {
            Token::Null => Done,
            Token::Text(split, s) => {
                self.pending_table_text.push((split, s));
                Done
            }
            token => {
                let pending = std::mem::take(&mut self.pending_table_text);
                let misplaced = pending.iter().any(|(split, s)| match split {
                    Split::Space => false,
                    Split::Other => true,
                    Split::Unsplit => s.bytes().any(|b| !b.is_ascii_whitespace()),
                });
                for (split, s) in pending {
                    if misplaced {
                        self.fostered(Token::Text(split, s));
                    } else {
                        self.insert_text(s);
                    }
                }
                Outcome::Reprocess(self.orig_mode, token)
            }
        }
    }

    fn in_caption(&mut self, token: Token) -> Outcome {
        match token {
            Token::Tag(t)
                if matches!(
                    start(&t),
                    "caption"
                        | "col"
                        | "colgroup"
                        | "tbody"
                        | "td"
                        | "tfoot"
                        | "th"
                        | "thead"
                        | "tr"
                ) || matches!(end(&t), "table" | "caption") =>
            {
                if !self.in_scope(Scope::Table, "caption") {
                    return Done;
                }
                self.close("caption");
                self.clear_formatting_to_marker();
                if end(&t) == "caption" {
                    self.mode = Mode::InTable;
                    Done
                } else {
                    Outcome::Reprocess(Mode::InTable, Token::Tag(t))
                }
            }
            Token::Tag(t)
                if matches!(
                    end(&t),
                    "body"
                        | "col"
                        | "colgroup"
                        | "html"
                        | "tbody"
                        | "td"
                        | "tfoot"
                        | "th"
                        | "thead"
                        | "tr"
                ) =>
            {
                Done
            }
            token => self.step(Mode::InBody, token),
        }
    }

    fn in_column_group(&mut self, token: Token) -> Outcome {
        match token {
            Token::Text(Split::Unsplit, s) => return Outcome::SplitSpace(s),
            Token::Text(Split::Space, s) => return self.insert_text(s),
            Token::Comment => return self.comment(),
            Token::Eof => return self.step(Mode::InBody, Token::Eof),
            Token::Tag(t) if start(&t) == "html" => return self.step(Mode::InBody, Token::Tag(t)),
            Token::Tag(t) if start(&t) == "col" => {
                self.insert_void(t);
                return Done;
            }
            Token::Tag(ref t) if t.name == "template" => return self.step(Mode::InHead, token),
            Token::Tag(ref t) if end(t) == "colgroup" => {
                if self.current_is("colgroup") {
                    self.pop();
                    self.mode = Mode::InTable;
                }
                return Done;
            }
            Token::Tag(ref t) if end(t) == "col" => return Done,
            _ => {}
        }
        if self.current_is("colgroup") {
            self.pop();
            Outcome::Reprocess(Mode::InTable, token)
        } else {
            Done
        }
    }

    fn in_table_body(&mut self, token: Token) -> Outcome {
        match token {
            Token::Tag(t) if !t.end => match t.name.as_str() {
                "tr" => {
                    self.clear_to_table_body();
                    self.insert_tag(t);
                    self.mode = Mode::InRow;
                    Done
                }
                "th" | "td" => {
                    self.clear_to_table_body();
                    self.insert_implied("tr");
                    Outcome::Reprocess(Mode::InRow, Token::Tag(t))
                }
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" => {
                    self.leave_table_body(Token::Tag(t))
                }
                _ => self.step(Mode::InTable, Token::Tag(t)),
            },
            Token::Tag(t) => match t.name.as_str() {
                "tbody" | "tfoot" | "thead" => {
                    if self.in_scope(Scope::Table, &t.name) {
                        self.clear_to_table_body();
                        self.pop();
                        self.mode = Mode::InTable;
                    }
                    Done
                }
                "table" => self.leave_table_body(Token::Tag(t)),
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" | "tr" => Done,
                _ => self.step(Mode::InTable, Token::Tag(t)),
            },
            token => self.step(Mode::InTable, token),
        }
    }

    fn leave_table_body(&mut self, token: Token) -> Outcome {
        let open = self.in_scope_where(Scope::Table, |id| {
            matches!(self.html_name(id), "table" | "tbody" | "tfoot")
        });
        if !open {
            return Done;
        }
        self.clear_to_table_body();
        self.pop();
        Outcome::Reprocess(Mode::InTable, token)
    }

    fn end_row(&mut self) {
        self.clear_to_row();
        self.pop();
    }

    fn in_row(&mut self, token: Token) -> Outcome {
        match token {
            Token::Tag(t) if !t.end => match t.name.as_str() {
                "th" | "td" => {
                    self.clear_to_row();
                    self.insert_tag(t);
                    self.mode = Mode::InCell;
                    self.push_marker();
                    Done
                }
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" | "tr" => {
                    self.leave_row(Token::Tag(t))
                }
                _ => self.step(Mode::InTable, Token::Tag(t)),
            },
            Token::Tag(t) => match t.name.as_str() {
                "tr" => {
                    if self.in_scope(Scope::Table, "tr") {
                        self.end_row();
                        self.mode = Mode::InTableBody;
                    }
                    Done
                }
                "table" => self.leave_row(Token::Tag(t)),
                "tbody" | "tfoot" | "thead" => {
                    if self.in_scope(Scope::Table, &t.name) {
                        self.leave_row(Token::Tag(t))
                    } else {
                        Done
                    }
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" => Done,
                _ => self.step(Mode::InTable, Token::Tag(t)),
            },
            token => self.step(Mode::InTable, token),
        }
    }

    fn leave_row(&mut self, token: Token) -> Outcome {
        if !self.in_scope(Scope::Table, "tr") {
            return Done;
        }
        self.end_row();
        Outcome::Reprocess(Mode::InTableBody, token)
    }

    fn in_cell(&mut self, token: Token) -> Outcome {
        match token {
            Token::Tag(t) if matches!(end(&t), "td" | "th") => {
                if self.in_scope(Scope::Table, &t.name) {
                    self.close(&t.name);
                    self.clear_formatting_to_marker();
                    self.mode = Mode::InRow;
                }
                Done
            }
            Token::Tag(t)
                if matches!(
                    start(&t),
                    "caption"
                        | "col"
                        | "colgroup"
                        | "tbody"
                        | "td"
                        | "tfoot"
                        | "th"
                        | "thead"
                        | "tr"
                ) =>
            {
                let open = self
                    .in_scope_where(Scope::Table, |id| matches!(self.html_name(id), "td" | "th"));
                if !open {
                    return Done;
                }
                self.close_cell();
                Outcome::Reprocess(Mode::InRow, Token::Tag(t))
            }
            Token::Tag(t)
                if matches!(end(&t), "body" | "caption" | "col" | "colgroup" | "html") =>
            {
                Done
            }
            Token::Tag(t) if matches!(end(&t), "table" | "tbody" | "tfoot" | "thead" | "tr") => {
                if !self.in_scope(Scope::Table, &t.name) {
                    return Done;
                }
                self.close_cell();
                Outcome::Reprocess(Mode::InRow, Token::Tag(t))
            }
            token => self.step(Mode::InBody, token),
        }
    }

    fn in_template(&mut self, token: Token) -> Outcome {
        let mode = match &token {
            Token::Text(..) | Token::Comment => return self.step(Mode::InBody, token),
            Token::Eof => {
                if !self.has_open("template") {
                    return Done;
                }
                self.end_template();
                return Outcome::Reprocess(self.mode, token);
            }
            Token::Tag(t) if t.name == "template" => return self.step(Mode::InHead, token),
            Token::Tag(t) if !t.end => match t.name.as_str() {
                "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                | "style" | "title" => return self.step(Mode::InHead, token),
                "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => Mode::InTable,
                "col" => Mode::InColumnGroup,
                "tr" => Mode::InTableBody,
                "td" | "th" => Mode::InRow,
                _ => Mode::InBody,
            },
            _ => return Done,
        };
        self.template_modes.pop();
        self.template_modes.push(mode);
        Outcome::Reprocess(mode, token)
    }

    fn after_body(&mut self, token: Token) -> Outcome {
        match token {
            Token::Text(Split::Unsplit, s) => Outcome::SplitSpace(s),
            Token::Text(Split::Space, _) => self.step(Mode::InBody, token),
            Token::Comment => match self.open.first() {
                Some(&root) => self.comment_under(root),
                None => Done,
            },
            Token::Tag(ref t) if start(t) == "html" => self.step(Mode::InBody, token),
            Token::Tag(ref t) if end(t) == "html" => {
                self.mode = Mode::AfterAfterBody;
                Done
            }
            Token::Eof => Done,
            token => Outcome::Reprocess(Mode::InBody, token),
        }
    }

    fn in_frameset(&mut self, token: Token) -> Outcome {
        match token {
            Token::Text(Split::Unsplit, s) => Outcome::SplitSpace(s),
            Token::Text(Split::Space, s) => self.insert_text(s),
            Token::Comment => self.comment(),
            Token::Tag(t) => match (t.end, t.name.as_str()) {
                (false, "html") => self.step(Mode::InBody, Token::Tag(t)),
                (false, "frameset") => {
                    self.insert_tag(t);
                    Done
                }
                (true, "frameset") => {
                    if self.open.len() > 1 {
                        self.pop();
                        if !self.current_is("frameset") {
                            self.mode = Mode::AfterFrameset;
                        }
                    }
                    Done
                }
                (false, "frame") => {
                    self.insert_void(t);
                    Done
                }
                (false, "noframes") => self.step(Mode::InHead, Token::Tag(t)),
                _ => Done,
            },
            _ => Done,
        }
    }

    fn after_frameset(&mut self, token: Token) -> Outcome {
        match token {
            Token::Text(Split::Unsplit, s) => Outcome::SplitSpace(s),
            Token::Text(Split::Space, s) => self.insert_text(s),
            Token::Comment => self.comment(),
            Token::Tag(ref t) if start(t) == "html" => self.step(Mode::InBody, token),
            Token::Tag(ref t) if end(t) == "html" => {
                self.mode = Mode::AfterAfterFrameset;
                Done
            }
            Token::Tag(ref t) if start(t) == "noframes" => self.step(Mode::InHead, token),
            _ => Done,
        }
    }

    fn after_after_body(&mut self, token: Token) -> Outcome {
        match token {
            Token::Text(Split::Unsplit, s) => Outcome::SplitSpace(s),
            Token::Text(Split::Space, _) => self.step(Mode::InBody, token),
            Token::Comment => self.comment_under(super::DOCUMENT),
            Token::Tag(ref t) if start(t) == "html" => self.step(Mode::InBody, token),
            Token::Eof => Done,
            token => Outcome::Reprocess(Mode::InBody, token),
        }
    }

    fn after_after_frameset(&mut self, token: Token) -> Outcome {
        match token {
            Token::Text(Split::Unsplit, s) => Outcome::SplitSpace(s),
            Token::Text(Split::Space, _) => self.step(Mode::InBody, token),
            Token::Comment => self.comment_under(super::DOCUMENT),
            Token::Tag(ref t) if matches!(start(t), "html") => self.step(Mode::InBody, token),
            Token::Tag(ref t) if start(t) == "noframes" => self.step(Mode::InHead, token),
            _ => Done,
        }
    }
}

fn is_hidden(tag: &Tag) -> bool {
    tag.attrs
        .iter()
        .any(|a| a.name == "type" && a.value.eq_ignore_ascii_case("hidden"))
}
