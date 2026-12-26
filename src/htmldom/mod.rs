// HTML5 parsing, the part that changes what sucher renders (ADR 0008): the
// tokenizer with every named character reference and the tree builder of the
// standard, behaving like html5ever with scripting on. The result is a plain
// owned tree that `html.rs` walks.
//
// Input comes from files and mail from strangers, so unlike a browser this
// parser caps what a document can cost: open elements, tree depth, and the
// elements it re-creates for misnested formatting tags.

mod entities;
mod tokenizer;
mod tree;

/// Start tags are ignored while this many elements are open. Above the walker's
/// own recursion budget (500), so nothing it would render is affected, and it
/// keeps every scan of the open elements constant.
const MAX_OPEN: usize = 512;

/// Misnested formatting can move subtrees deeper than the open elements ever
/// were, so the finished tree is cut here. Recursive walks (and `Drop`) over a
/// [`Node`] are therefore safe.
const MAX_TREE_DEPTH: usize = 600;

#[derive(Debug)]
pub(crate) struct Attribute {
    /// ASCII-lowercased; `xlink:href` and friends are `href` inside SVG/MathML.
    pub(crate) name: String,
    pub(crate) value: String,
}

#[derive(Debug)]
pub(crate) enum NodeData {
    Document,
    /// `name` is ASCII-lowercased, also for SVG's camelCase elements.
    Element {
        name: String,
        attrs: Vec<Attribute>,
    },
    Text(String),
    /// The text is not kept, but a comment still splits the text around it.
    Comment,
}

#[derive(Debug)]
pub(crate) struct Node {
    pub(crate) data: NodeData,
    /// A `<template>`'s contents are not its children and are dropped.
    pub(crate) children: Vec<Node>,
}

/// Parse a document. Total: every input yields a tree.
pub(crate) fn parse(html: &str) -> Node {
    let html = html.strip_prefix('\u{feff}').unwrap_or(html);
    // Newlines are normalised before anything else looks at the input.
    let normalised;
    let html = if html.contains('\r') {
        normalised = html.replace("\r\n", "\n").replace('\r', "\n");
        &normalised
    } else {
        html
    };
    tokenizer::run(html).finish()
}

#[cfg(test)]
mod tests;
