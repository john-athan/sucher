// Tree construction: the standard's insertion modes, stack of open elements and
// list of active formatting elements. Rule order follows html5ever's
// `tree_builder/rules.rs`, including where it differs from the standard.

use std::collections::HashSet;

use super::tokenizer::RawKind;
use super::{Attribute, MAX_OPEN, MAX_TREE_DEPTH, Node, NodeData};

pub(super) struct Tag {
    pub(super) end: bool,
    pub(super) name: String,
    pub(super) attrs: Vec<Attribute>,
    pub(super) self_closing: bool,
}

#[derive(Default)]
pub(super) struct Doctype {
    pub(super) name: String,
    pub(super) public: Option<String>,
    pub(super) system: Option<String>,
    pub(super) force_quirks: bool,
}

/// Whether a run of characters is known to be all whitespace or all not.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Split {
    Unsplit,
    Space,
    Other,
}

pub(super) enum Token {
    Tag(Tag),
    Text(Split, String),
    Comment,
    Null,
    Eof,
}

impl Token {
    pub(super) fn text(s: String) -> Token {
        Token::Text(Split::Unsplit, s)
    }
}

/// How the tokenizer goes on after a token.
pub(super) enum Next {
    Data,
    Raw(String, RawKind),
    Plaintext,
}

enum Outcome {
    Done,
    Reprocess(Mode, Token),
    /// The mode treats whitespace and other characters differently.
    SplitSpace(String),
    Switch(Next),
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Initial,
    BeforeHtml,
    BeforeHead,
    InHead,
    AfterHead,
    InBody,
    Text,
    InTable,
    InTableText,
    InCaption,
    InColumnGroup,
    InTableBody,
    InRow,
    InCell,
    InTemplate,
    AfterBody,
    InFrameset,
    AfterFrameset,
    AfterAfterBody,
    AfterAfterFrameset,
}

#[derive(Clone, Copy, PartialEq)]
enum Ns {
    Html,
    Svg,
    Math,
}

type Id = usize;

const DOCUMENT: Id = 0;

struct Slot {
    parent: Option<Id>,
    children: Vec<Id>,
    data: NodeData,
    ns: Ns,
    /// Where a `<template>`'s contents go instead of its children.
    contents: Option<Id>,
}

/// An entry of the list of active formatting elements; None in the list is a
/// marker.
struct Formatting {
    id: Id,
    name: String,
    /// Sorted, so two tags compare without regard to attribute order.
    attrs: Vec<(String, String)>,
}

/// Beyond this the oldest formatting element is forgotten.
const MAX_FORMATTING: usize = 128;

pub(super) struct Builder {
    nodes: Vec<Slot>,
    open: Vec<Id>,
    formatting: Vec<Option<Formatting>>,
    mode: Mode,
    orig_mode: Mode,
    template_modes: Vec<Mode>,
    pending_table_text: Vec<(Split, String)>,
    quirks: bool,
    head: Option<Id>,
    form: Option<Id>,
    frameset_ok: bool,
    pub(super) ignore_lf: bool,
    foster: bool,
    /// Bytes still to spend on re-creating formatting elements. Without a limit
    /// a small file can multiply one long `<a href>` into gigabytes.
    clone_budget: usize,
}

// The element sets of the standard, all for HTML elements.

fn is_cursory_implied_end(n: &str) -> bool {
    matches!(
        n,
        "dd" | "dt" | "li" | "option" | "optgroup" | "p" | "rb" | "rp" | "rt" | "rtc"
    )
}

fn is_thorough_implied_end(n: &str) -> bool {
    is_cursory_implied_end(n)
        || matches!(
            n,
            "caption" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr"
        )
}

fn is_heading(n: &str) -> bool {
    matches!(n, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

#[rustfmt::skip]
fn is_special(n: &str) -> bool {
    matches!(n,
        "address" | "applet" | "area" | "article" | "aside" | "base" | "basefont" | "bgsound"
        | "blockquote" | "body" | "br" | "button" | "caption" | "center" | "col" | "colgroup"
        | "dd" | "details" | "dir" | "div" | "dl" | "dt" | "embed" | "fieldset" | "figcaption"
        | "figure" | "footer" | "form" | "frame" | "frameset" | "h1" | "h2" | "h3" | "h4" | "h5"
        | "h6" | "head" | "header" | "hgroup" | "hr" | "html" | "iframe" | "img" | "input"
        | "isindex" | "li" | "link" | "listing" | "main" | "marquee" | "menu" | "meta" | "nav"
        | "noembed" | "noframes" | "noscript" | "object" | "ol" | "p" | "param" | "plaintext"
        | "pre" | "script" | "section" | "select" | "source" | "style" | "summary" | "table"
        | "tbody" | "td" | "template" | "textarea" | "tfoot" | "th" | "thead" | "title" | "tr"
        | "track" | "ul" | "wbr" | "xmp")
}

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Default,
    ListItem,
    Button,
    Table,
}

/// Start tags still honoured when too many elements are open: they never stay
/// open, or their content would otherwise turn into markup or visible text.
fn allowed_when_full(n: &str) -> bool {
    matches!(
        n,
        "area"
            | "br"
            | "embed"
            | "img"
            | "keygen"
            | "wbr"
            | "input"
            | "param"
            | "source"
            | "track"
            | "hr"
            | "base"
            | "basefont"
            | "bgsound"
            | "link"
            | "meta"
            | "title"
            | "textarea"
            | "style"
            | "script"
            | "xmp"
            | "iframe"
            | "noembed"
            | "noframes"
            | "noscript"
            | "plaintext"
    )
}

/// Doctypes that put a document into quirks mode, lowercase.
#[rustfmt::skip]
const QUIRKY_PUBLIC_PREFIXES: [&str; 55] = [
    "-//advasoft ltd//dtd html 3.0 aswedit + extensions//",
    "-//as//dtd html 3.0 aswedit + extensions//",
    "-//ietf//dtd html 2.0 level 1//",
    "-//ietf//dtd html 2.0 level 2//",
    "-//ietf//dtd html 2.0 strict level 1//",
    "-//ietf//dtd html 2.0 strict level 2//",
    "-//ietf//dtd html 2.0 strict//",
    "-//ietf//dtd html 2.0//",
    "-//ietf//dtd html 2.1e//",
    "-//ietf//dtd html 3.0//",
    "-//ietf//dtd html 3.2 final//",
    "-//ietf//dtd html 3.2//",
    "-//ietf//dtd html 3//",
    "-//ietf//dtd html level 0//",
    "-//ietf//dtd html level 1//",
    "-//ietf//dtd html level 2//",
    "-//ietf//dtd html level 3//",
    "-//ietf//dtd html strict level 0//",
    "-//ietf//dtd html strict level 1//",
    "-//ietf//dtd html strict level 2//",
    "-//ietf//dtd html strict level 3//",
    "-//ietf//dtd html strict//",
    "-//ietf//dtd html//",
    "-//metrius//dtd metrius presentational//",
    "-//microsoft//dtd internet explorer 2.0 html strict//",
    "-//microsoft//dtd internet explorer 2.0 html//",
    "-//microsoft//dtd internet explorer 2.0 tables//",
    "-//microsoft//dtd internet explorer 3.0 html strict//",
    "-//microsoft//dtd internet explorer 3.0 html//",
    "-//microsoft//dtd internet explorer 3.0 tables//",
    "-//netscape comm. corp.//dtd html//",
    "-//netscape comm. corp.//dtd strict html//",
    "-//o'reilly and associates//dtd html 2.0//",
    "-//o'reilly and associates//dtd html extended 1.0//",
    "-//o'reilly and associates//dtd html extended relaxed 1.0//",
    "-//softquad software//dtd hotmetal pro 6.0::19990601::extensions to html 4.0//",
    "-//softquad//dtd hotmetal pro 4.0::19971010::extensions to html 4.0//",
    "-//spyglass//dtd html 2.0 extended//",
    "-//sq//dtd html 2.0 hotmetal + extensions//",
    "-//sun microsystems corp.//dtd hotjava html//",
    "-//sun microsystems corp.//dtd hotjava strict html//",
    "-//w3c//dtd html 3 1995-03-24//",
    "-//w3c//dtd html 3.2 draft//",
    "-//w3c//dtd html 3.2 final//",
    "-//w3c//dtd html 3.2//",
    "-//w3c//dtd html 3.2s draft//",
    "-//w3c//dtd html 4.0 frameset//",
    "-//w3c//dtd html 4.0 transitional//",
    "-//w3c//dtd html experimental 19960712//",
    "-//w3c//dtd html experimental 970421//",
    "-//w3c//dtd w3 html//",
    "-//w3o//dtd w3 html 3.0//",
    "-//webtechs//dtd mozilla html 2.0//",
    "-//webtechs//dtd mozilla html//",
    // Quirky only without a system identifier, checked separately.
    "-//w3c//dtd html 4.01 frameset//",
];

fn is_quirky(d: &Doctype) -> bool {
    if d.force_quirks || d.name != "html" {
        return true;
    }
    let public = d.public.as_ref().map(|s| s.to_ascii_lowercase());
    let system = d.system.as_ref().map(|s| s.to_ascii_lowercase());
    if system.as_deref() == Some("http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd") {
        return true;
    }
    let Some(p) = public.as_deref() else {
        return false;
    };
    let (conditional, always) = QUIRKY_PUBLIC_PREFIXES.split_last().unwrap_or((&"", &[]));
    matches!(
        p,
        "-//w3o//dtd w3 html strict 3.0//en//" | "-/w3c/dtd html 4.0 transitional/en" | "html"
    ) || always.iter().any(|q| p.starts_with(q))
        || (system.is_none()
            && (p.starts_with(conditional)
                || p.starts_with("-//w3c//dtd html 4.01 transitional//")))
}

/// Append to `out` without the `xlink:` / `xml:` / `xmlns:` prefix that names a
/// namespace in SVG and MathML.
fn strip_foreign_prefixes(attrs: &mut [Attribute]) {
    for a in attrs {
        let local = match a.name.as_str() {
            "xlink:actuate" | "xlink:arcrole" | "xlink:href" | "xlink:role" | "xlink:show"
            | "xlink:title" | "xlink:type" => &a.name[6..],
            "xml:lang" | "xml:space" => &a.name[4..],
            "xmlns:xlink" => "xlink",
            _ => continue,
        };
        a.name = local.to_string();
    }
}

fn copy_attrs(attrs: &[Attribute]) -> Vec<Attribute> {
    attrs
        .iter()
        .map(|a| Attribute {
            name: a.name.clone(),
            value: a.value.clone(),
        })
        .collect()
}

impl Builder {
    pub(super) fn new(input_len: usize) -> Builder {
        let mut b = Builder {
            nodes: Vec::new(),
            open: Vec::new(),
            formatting: Vec::new(),
            mode: Mode::Initial,
            orig_mode: Mode::InBody,
            template_modes: Vec::new(),
            pending_table_text: Vec::new(),
            quirks: false,
            head: None,
            form: None,
            frameset_ok: true,
            ignore_lf: false,
            foster: false,
            clone_budget: input_len.saturating_mul(2).saturating_add(1 << 20),
        };
        b.create(NodeData::Document, Ns::Html);
        b
    }

    /// The finished tree, cut at [`MAX_TREE_DEPTH`].
    pub(super) fn finish(mut self) -> Node {
        let mut take = |id: Id| {
            let slot = &mut self.nodes[id];
            let data = std::mem::replace(&mut slot.data, NodeData::Comment);
            (data, std::mem::take(&mut slot.children).into_iter())
        };
        let (data, children) = take(DOCUMENT);
        let mut stack = vec![(
            Node {
                data,
                children: Vec::new(),
            },
            children,
        )];
        loop {
            let depth = stack.len();
            let Some((_, rest)) = stack.last_mut() else {
                break;
            };
            if let Some(id) = rest.next() {
                let (data, children) = take(id);
                let children = if depth < MAX_TREE_DEPTH {
                    children
                } else {
                    Vec::new().into_iter()
                };
                stack.push((
                    Node {
                        data,
                        children: Vec::new(),
                    },
                    children,
                ));
            } else if let Some((node, _)) = stack.pop() {
                match stack.last_mut() {
                    Some((parent, _)) => parent.children.push(node),
                    None => return node,
                }
            }
        }
        Node {
            data: NodeData::Document,
            children: Vec::new(),
        }
    }

    /// Whether `<![CDATA[` is text here.
    pub(super) fn in_foreign_content(&self) -> bool {
        self.open
            .last()
            .is_some_and(|&id| self.nodes[id].ns != Ns::Html)
    }

    pub(super) fn doctype(&mut self, doctype: Doctype) {
        self.ignore_lf = false;
        // Anywhere but at the start a doctype is ignored.
        if self.mode == Mode::Initial {
            self.quirks = is_quirky(&doctype);
            self.mode = Mode::BeforeHtml;
        }
    }

    pub(super) fn token(&mut self, mut token: Token) -> Next {
        if std::mem::take(&mut self.ignore_lf)
            && let Token::Text(_, s) = &mut token
            && s.starts_with('\n')
        {
            s.remove(0);
            if s.is_empty() {
                return Next::Data;
            }
        }
        if self.open.len() >= MAX_OPEN
            && let Token::Tag(t) = &token
            && !t.end
            && !allowed_when_full(&t.name)
        {
            return Next::Data;
        }
        // What follows the piece split off a run of characters.
        let mut pending = None;
        loop {
            let outcome = if self.is_foreign(&token) {
                self.step_foreign(token)
            } else {
                self.step(self.mode, token)
            };
            token = match outcome {
                Outcome::Done => match pending.take() {
                    Some(rest) => Token::text(rest),
                    None => return Next::Data,
                },
                Outcome::Reprocess(mode, again) => {
                    self.mode = mode;
                    again
                }
                Outcome::SplitSpace(mut s) => {
                    let space = s.bytes().next().is_some_and(|b| b.is_ascii_whitespace());
                    let len = s
                        .bytes()
                        .position(|b| b.is_ascii_whitespace() != space)
                        .unwrap_or(s.len());
                    if len < s.len() {
                        pending = Some(s.split_off(len));
                    }
                    Token::Text(if space { Split::Space } else { Split::Other }, s)
                }
                Outcome::Switch(next) => return next,
            };
        }
    }

    // Nodes.

    fn create(&mut self, data: NodeData, ns: Ns) -> Id {
        self.nodes.push(Slot {
            parent: None,
            children: Vec::new(),
            data,
            ns,
            contents: None,
        });
        self.nodes.len() - 1
    }

    fn create_element(&mut self, ns: Ns, name: String, attrs: Vec<Attribute>) -> Id {
        let template = ns == Ns::Html && name == "template";
        let id = self.create(NodeData::Element { name, attrs }, ns);
        if template {
            self.nodes[id].contents = Some(self.create(NodeData::Document, Ns::Html));
        }
        id
    }

    fn name(&self, id: Id) -> &str {
        match &self.nodes[id].data {
            NodeData::Element { name, .. } => name,
            _ => "",
        }
    }

    /// The name of an HTML element, "" for anything else.
    fn html_name(&self, id: Id) -> &str {
        match self.nodes[id].ns {
            Ns::Html => self.name(id),
            _ => "",
        }
    }

    fn is(&self, id: Id, name: &str) -> bool {
        self.html_name(id) == name
    }

    fn current(&self) -> Id {
        self.open.last().copied().unwrap_or(DOCUMENT)
    }

    fn current_is(&self, name: &str) -> bool {
        self.is(self.current(), name)
    }

    fn has_open(&self, name: &str) -> bool {
        self.open.iter().any(|&id| self.is(id, name))
    }

    fn detach(&mut self, child: Id) {
        if let Some(p) = self.nodes[child].parent.take()
            && let Some(i) = self.nodes[p].children.iter().rposition(|&c| c == child)
        {
            self.nodes[p].children.remove(i);
        }
    }

    fn append(&mut self, parent: Id, child: Id) {
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }

    // The appropriate place for inserting a node: the parent, and the sibling to
    // insert before when a table's misplaced content is fostered out of it.
    fn place(&self, target: Option<Id>) -> (Id, Option<Id>) {
        let target = target.unwrap_or_else(|| self.current());
        let fostered = self.foster
            && matches!(
                self.html_name(target),
                "table" | "tbody" | "tfoot" | "thead" | "tr"
            );
        if !fostered {
            return (self.nodes[target].contents.unwrap_or(target), None);
        }
        for (i, &id) in self.open.iter().enumerate().rev() {
            if let Some(contents) = self.nodes[id].contents {
                return (contents, None);
            }
            if self.is(id, "table") {
                return match self.nodes[id].parent {
                    Some(parent) => (parent, Some(id)),
                    None => (self.open[i.saturating_sub(1)], None),
                };
            }
        }
        (self.open.first().copied().unwrap_or(DOCUMENT), None)
    }

    /// Index among `parent`'s children where an insert before `sibling` goes.
    fn index_before(&self, parent: Id, sibling: Option<Id>) -> usize {
        let children = &self.nodes[parent].children;
        sibling
            .and_then(|s| children.iter().rposition(|&c| c == s))
            .unwrap_or(children.len())
    }

    fn insert_node(&mut self, (parent, before): (Id, Option<Id>), child: Id) {
        self.detach(child);
        let at = self.index_before(parent, before);
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.insert(at, child);
    }

    /// Text joins an adjacent text node, as in the DOM.
    fn insert_text(&mut self, text: String) -> Outcome {
        let (parent, before) = self.place(None);
        let at = self.index_before(parent, before);
        if at > 0 {
            let prev = self.nodes[parent].children[at - 1];
            if let NodeData::Text(t) = &mut self.nodes[prev].data {
                t.push_str(&text);
                return Outcome::Done;
            }
        }
        let id = self.create(NodeData::Text(text), Ns::Html);
        self.nodes[id].parent = Some(parent);
        self.nodes[parent].children.insert(at, id);
        Outcome::Done
    }

    fn comment(&mut self) -> Outcome {
        let id = self.create(NodeData::Comment, Ns::Html);
        let place = self.place(None);
        self.insert_node(place, id);
        Outcome::Done
    }

    fn comment_under(&mut self, parent: Id) -> Outcome {
        let id = self.create(NodeData::Comment, Ns::Html);
        self.append(parent, id);
        Outcome::Done
    }

    fn insert(&mut self, ns: Ns, name: String, attrs: Vec<Attribute>, push: bool) -> Id {
        let place = self.place(None);
        let id = self.create_element(ns, name, attrs);
        self.insert_node(place, id);
        if push {
            self.open.push(id);
        }
        id
    }

    fn insert_tag(&mut self, tag: Tag) -> Id {
        self.insert(Ns::Html, tag.name, tag.attrs, true)
    }

    fn insert_void(&mut self, tag: Tag) -> Id {
        self.insert(Ns::Html, tag.name, tag.attrs, false)
    }

    fn insert_implied(&mut self, name: &str) -> Id {
        self.insert(Ns::Html, name.to_string(), Vec::new(), true)
    }

    fn create_root(&mut self, attrs: Vec<Attribute>) {
        let id = self.create_element(Ns::Html, "html".to_string(), attrs);
        self.append(DOCUMENT, id);
        self.open.push(id);
    }

    fn raw_text(&mut self, tag: Tag, kind: RawKind) -> Outcome {
        let name = tag.name.clone();
        self.insert_tag(tag);
        self.orig_mode = self.mode;
        self.mode = Mode::Text;
        Outcome::Switch(Next::Raw(name, kind))
    }

    /// Give a repeated `<html>` / `<body>` tag's new attributes to the element.
    fn merge_attrs(&mut self, id: Id, more: Vec<Attribute>) {
        if let NodeData::Element { attrs, .. } = &mut self.nodes[id].data
            && !more.is_empty()
            // Bounded, so a file of such tags cannot grow one list forever.
            && attrs.len() < 256
        {
            let have: HashSet<String> = attrs.iter().map(|a| a.name.clone()).collect();
            attrs.extend(more.into_iter().filter(|a| !have.contains(&a.name)));
        }
    }

    // Scopes and popping.

    fn bounds(&self, id: Id, scope: Scope) -> bool {
        let slot = &self.nodes[id];
        let name = self.name(id);
        match slot.ns {
            Ns::Html if scope == Scope::Table => matches!(name, "html" | "table" | "template"),
            Ns::Html => {
                matches!(
                    name,
                    "applet"
                        | "caption"
                        | "html"
                        | "table"
                        | "td"
                        | "th"
                        | "marquee"
                        | "object"
                        | "select"
                        | "template"
                ) || (scope == Scope::ListItem && matches!(name, "ol" | "ul"))
                    || (scope == Scope::Button && name == "button")
            }
            _ if scope == Scope::Table => false,
            Ns::Math => matches!(name, "mi" | "mo" | "mn" | "ms" | "mtext"),
            Ns::Svg => matches!(name, "foreignobject" | "desc" | "title"),
        }
    }

    fn in_scope_where(&self, scope: Scope, pred: impl Fn(Id) -> bool) -> bool {
        for &id in self.open.iter().rev() {
            if pred(id) {
                return true;
            }
            if self.bounds(id, scope) {
                return false;
            }
        }
        false
    }

    fn in_scope(&self, scope: Scope, name: &str) -> bool {
        self.in_scope_where(scope, |id| self.is(id, name))
    }

    fn pop(&mut self) {
        self.open.pop();
    }

    fn pop_until_where(&mut self, pred: impl Fn(&str) -> bool) {
        while let Some(id) = self.open.pop() {
            if pred(self.html_name(id)) {
                break;
            }
        }
    }

    fn pop_until(&mut self, name: &str) {
        self.pop_until_where(|n| n == name);
    }

    /// Pop down to the table context named, never past `<html>`.
    fn clear_to(&mut self, context: &[&str]) {
        while self.open.len() > 1 {
            let name = self.html_name(self.current());
            if context.contains(&name) || name == "html" || name == "template" {
                break;
            }
            self.pop();
        }
    }

    fn clear_to_table(&mut self) {
        self.clear_to(&["table"]);
    }

    fn clear_to_table_body(&mut self) {
        self.clear_to(&["tbody", "tfoot", "thead"]);
    }

    fn clear_to_row(&mut self) {
        self.clear_to(&["tr"]);
    }

    fn implied_end(&mut self, pred: impl Fn(&str) -> bool) {
        while !self.open.is_empty() && pred(self.html_name(self.current())) {
            self.pop();
        }
    }

    fn implied_end_except(&mut self, except: &str) {
        self.implied_end(|n| n != except && is_cursory_implied_end(n));
    }

    /// Generate implied end tags, then pop through `name`.
    fn close(&mut self, name: &str) {
        self.implied_end(is_cursory_implied_end);
        self.pop_until(name);
    }

    fn close_p(&mut self) {
        self.implied_end_except("p");
        self.pop_until("p");
    }

    fn close_p_in_button_scope(&mut self) {
        if self.in_scope(Scope::Button, "p") {
            self.close_p();
        }
    }

    fn close_cell(&mut self) {
        self.implied_end(is_cursory_implied_end);
        self.pop_until_where(|n| n == "td" || n == "th");
        self.clear_formatting_to_marker();
    }

    fn reset_mode(&self) -> Mode {
        for (i, &id) in self.open.iter().enumerate().rev() {
            match self.html_name(id) {
                "td" | "th" if i > 0 => return Mode::InCell,
                "tr" => return Mode::InRow,
                "tbody" | "thead" | "tfoot" => return Mode::InTableBody,
                "caption" => return Mode::InCaption,
                "colgroup" => return Mode::InColumnGroup,
                "table" => return Mode::InTable,
                "template" => return self.template_modes.last().copied().unwrap_or(Mode::InBody),
                "head" if i > 0 => return Mode::InHead,
                "body" => return Mode::InBody,
                "frameset" => return Mode::InFrameset,
                "html" if self.head.is_none() => return Mode::BeforeHead,
                "html" => return Mode::AfterHead,
                _ => {}
            }
        }
        Mode::InBody
    }

    fn end_template(&mut self) {
        self.pop_until("template");
        self.clear_formatting_to_marker();
        self.template_modes.pop();
        self.mode = self.reset_mode();
    }

    // Active formatting elements.

    fn formatting_index(&self, id: Id) -> Option<usize> {
        self.formatting
            .iter()
            .position(|e| e.as_ref().is_some_and(|f| f.id == id))
    }

    /// Index of the last entry after the last marker that `pred` accepts.
    fn find_formatting(&self, pred: impl Fn(&Formatting) -> bool) -> Option<usize> {
        for (i, entry) in self.formatting.iter().enumerate().rev() {
            match entry {
                Some(f) if pred(f) => return Some(i),
                Some(_) => {}
                None => break,
            }
        }
        None
    }

    fn push_marker(&mut self) {
        self.formatting.push(None);
    }

    fn clear_formatting_to_marker(&mut self) {
        while let Some(Some(_)) = self.formatting.pop() {}
    }

    /// A new element with the name and attributes of an existing one, or None
    /// once the budget is spent.
    fn clone_element(&mut self, id: Id) -> Option<Id> {
        let NodeData::Element { name, attrs } = &self.nodes[id].data else {
            return None;
        };
        let cost = 64
            + attrs
                .iter()
                .map(|a| a.name.len() + a.value.len())
                .sum::<usize>();
        self.clone_budget = self.clone_budget.checked_sub(cost)?;
        let (name, attrs) = (name.clone(), copy_attrs(attrs));
        Some(self.create_element(Ns::Html, name, attrs))
    }

    fn insert_formatting(&mut self, tag: Tag) {
        let mut key: Vec<(String, String)> = tag
            .attrs
            .iter()
            .map(|a| (a.name.clone(), a.value.clone()))
            .collect();
        key.sort_unstable();
        // At most three identical elements are remembered.
        let (mut matches, mut earliest) = (0, None);
        for (i, entry) in self.formatting.iter().enumerate().rev() {
            let Some(f) = entry else { break };
            if f.name == tag.name && f.attrs == key {
                matches += 1;
                earliest = Some(i);
            }
        }
        if matches >= 3
            && let Some(i) = earliest
        {
            self.formatting.remove(i);
        }
        let name = tag.name.clone();
        let id = self.insert_tag(tag);
        self.formatting.push(Some(Formatting {
            id,
            name,
            attrs: key,
        }));
        if self.formatting.len() > MAX_FORMATTING
            && let Some(i) = self.formatting.iter().position(Option::is_some)
        {
            self.formatting.remove(i);
        }
    }

    fn is_marker_or_open(&self, i: usize) -> bool {
        match &self.formatting[i] {
            None => true,
            Some(f) => self.open.iter().rev().any(|&id| id == f.id),
        }
    }

    fn reconstruct(&mut self) {
        let len = self.formatting.len();
        if len == 0 || self.is_marker_or_open(len - 1) {
            return;
        }
        let mut i = len - 1;
        while i > 0 && !self.is_marker_or_open(i - 1) {
            i -= 1;
        }
        for i in i..len {
            // Nothing is re-created past the limits; the text stays where it is.
            if self.open.len() >= MAX_OPEN {
                return;
            }
            let Some(old) = self.formatting[i].as_ref().map(|f| f.id) else {
                return;
            };
            let Some(id) = self.clone_element(old) else {
                return;
            };
            let place = self.place(None);
            self.insert_node(place, id);
            self.open.push(id);
            if let Some(f) = &mut self.formatting[i] {
                f.id = id;
            }
        }
    }

    /// The adoption agency algorithm, for a misnested formatting end tag.
    fn adoption(&mut self, subject: &str) {
        if self.current_is(subject) && self.formatting_index(self.current()).is_none() {
            self.pop();
            return;
        }
        for _ in 0..8 {
            let Some(fmt_index) = self.find_formatting(|f| f.name == subject) else {
                return self.any_other_end_tag(subject);
            };
            let Some(fmt) = self.formatting[fmt_index].as_ref().map(|f| f.id) else {
                return;
            };
            let Some(fmt_at) = self.open.iter().rposition(|&id| id == fmt) else {
                self.formatting.remove(fmt_index);
                return;
            };
            if !self.in_scope_where(Scope::Default, |id| id == fmt) {
                return;
            }
            let furthest = self.open[fmt_at..]
                .iter()
                .position(|&id| is_special(self.html_name(id)))
                .map(|i| i + fmt_at);
            let Some(furthest_at) = furthest else {
                self.open.truncate(fmt_at);
                self.formatting.remove(fmt_index);
                return;
            };
            let furthest = self.open[furthest_at];
            if fmt_at == 0 {
                return;
            }
            let common_ancestor = self.open[fmt_at - 1];
            // Where the new entry goes: after this node, or in `fmt`'s place.
            let mut bookmark = None;
            let mut at = furthest_at;
            let mut last = furthest;
            let mut steps = 0;
            loop {
                steps += 1;
                at -= 1;
                let mut node = self.open[at];
                if node == fmt {
                    break;
                }
                if steps > 3 {
                    if let Some(i) = self.formatting_index(node) {
                        self.formatting.remove(i);
                    }
                    self.open.remove(at);
                    continue;
                }
                let Some(entry) = self.formatting_index(node) else {
                    self.open.remove(at);
                    continue;
                };
                let Some(new) = self.clone_element(node) else {
                    return;
                };
                self.open[at] = new;
                if let Some(f) = &mut self.formatting[entry] {
                    f.id = new;
                }
                node = new;
                if last == furthest {
                    bookmark = Some(node);
                }
                self.detach(last);
                self.append(node, last);
                last = node;
            }
            let Some(new) = self.clone_element(fmt) else {
                return;
            };
            self.detach(last);
            let place = self.place(Some(common_ancestor));
            self.insert_node(place, last);
            let children = std::mem::take(&mut self.nodes[furthest].children);
            for &c in &children {
                self.nodes[c].parent = Some(new);
            }
            self.nodes[new].children = children;
            self.append(furthest, new);

            let Some(old) = self.formatting_index(fmt) else {
                return;
            };
            let Some(mut entry) = self.formatting[old].take() else {
                return;
            };
            entry.id = new;
            match bookmark.and_then(|b| self.formatting_index(b)) {
                Some(after) => {
                    self.formatting.insert(after + 1, Some(entry));
                    // `old` holds the hole `take` left, which is not a marker.
                    self.formatting
                        .remove(if after < old { old + 1 } else { old });
                }
                None => self.formatting[old] = Some(entry),
            }
            if let Some(i) = self.open.iter().rposition(|&id| id == fmt) {
                self.open.remove(i);
            }
            if let Some(i) = self.open.iter().rposition(|&id| id == furthest) {
                self.open.insert(i + 1, new);
            }
        }
    }

    fn any_other_end_tag(&mut self, name: &str) {
        for (i, &id) in self.open.iter().enumerate().rev() {
            if self.is(id, name) {
                self.implied_end_except(name);
                self.open.truncate(i);
                return;
            }
            if is_special(self.html_name(id)) {
                return;
            }
        }
    }

    // Foreign content.

    fn is_foreign(&self, token: &Token) -> bool {
        if matches!(token, Token::Eof) || self.open.is_empty() {
            return false;
        }
        let id = self.current();
        let slot = &self.nodes[id];
        let name = self.name(id);
        let start = match token {
            Token::Tag(t) if !t.end => Some(t.name.as_str()),
            _ => None,
        };
        let characters = matches!(token, Token::Text(..) | Token::Null);
        match slot.ns {
            Ns::Html => false,
            Ns::Math if matches!(name, "mi" | "mo" | "mn" | "ms" | "mtext") => {
                !(characters || start.is_some_and(|n| n != "mglyph" && n != "malignmark"))
            }
            Ns::Svg if matches!(name, "foreignobject" | "desc" | "title") => {
                !(characters || start.is_some())
            }
            Ns::Math if name == "annotation-xml" => {
                if start == Some("svg") {
                    false
                } else if characters || start.is_some() {
                    !self.is_html_annotation(id)
                } else {
                    true
                }
            }
            _ => true,
        }
    }

    fn is_html_annotation(&self, id: Id) -> bool {
        matches!(&self.nodes[id].data, NodeData::Element { attrs, .. } if attrs.iter().any(|a| {
            a.name == "encoding"
                && (a.value.eq_ignore_ascii_case("text/html")
                    || a.value.eq_ignore_ascii_case("application/xhtml+xml"))
        }))
    }

    fn enter_foreign(&mut self, ns: Ns, mut tag: Tag) -> Outcome {
        strip_foreign_prefixes(&mut tag.attrs);
        self.insert(ns, tag.name, tag.attrs, !tag.self_closing);
        Outcome::Done
    }

    fn step_foreign(&mut self, token: Token) -> Outcome {
        match token {
            Token::Null => self.insert_text("\u{fffd}".to_string()),
            Token::Text(_, text) => {
                if text.bytes().any(|b| !b.is_ascii_whitespace()) {
                    self.frameset_ok = false;
                }
                self.insert_text(text)
            }
            Token::Comment => self.comment(),
            Token::Eof => Outcome::Done,
            Token::Tag(tag) => {
                let breaks_out = match tag.name.as_str() {
                    "br" | "p" if tag.end => true,
                    _ if tag.end => false,
                    "b" | "big" | "blockquote" | "body" | "br" | "center" | "code" | "dd"
                    | "div" | "dl" | "dt" | "em" | "embed" | "h1" | "h2" | "h3" | "h4" | "h5"
                    | "h6" | "head" | "hr" | "i" | "img" | "li" | "listing" | "menu" | "meta"
                    | "nobr" | "ol" | "p" | "pre" | "ruby" | "s" | "small" | "span" | "strong"
                    | "strike" | "sub" | "sup" | "table" | "tt" | "u" | "ul" | "var" => true,
                    "font" => tag
                        .attrs
                        .iter()
                        .any(|a| matches!(a.name.as_str(), "color" | "face" | "size")),
                    _ => false,
                };
                if breaks_out {
                    while !self.open.is_empty() {
                        let id = self.current();
                        let name = self.name(id);
                        let stop = match self.nodes[id].ns {
                            Ns::Html => true,
                            Ns::Math => matches!(name, "mi" | "mo" | "mn" | "ms" | "mtext"),
                            Ns::Svg => matches!(name, "foreignobject" | "desc" | "title"),
                        };
                        if stop {
                            break;
                        }
                        self.pop();
                    }
                    self.step(self.mode, Token::Tag(tag))
                } else if !tag.end {
                    let ns = self.nodes[self.current()].ns;
                    self.enter_foreign(ns, tag)
                } else {
                    let mut i = self.open.len().saturating_sub(1);
                    let mut first = true;
                    while i > 0 {
                        let id = self.open[i];
                        if !first && self.nodes[id].ns == Ns::Html {
                            return self.step(self.mode, Token::Tag(tag));
                        }
                        if self.name(id).eq_ignore_ascii_case(&tag.name) {
                            self.open.truncate(i);
                            break;
                        }
                        first = false;
                        i -= 1;
                    }
                    Outcome::Done
                }
            }
        }
    }
}

mod rules;
