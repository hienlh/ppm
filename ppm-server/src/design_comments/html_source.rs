//! A parsed design file with the source position of every element start tag and end.
//!
//! TS reads positions from parse5 (`sourceCodeLocation`). html5ever builds the same HTML5 tree
//! but reports no offsets, so the tokenizer is fed one character at a time and each tag token
//! is located by how much input had been fed when it came out. A tag is emitted at its `>`, so
//! that gives its end; its start is the end of the previous token, and every start is checked
//! against the source (`<` + the tag name + a delimiter) before an element may carry it. An
//! element whose position cannot be proven has none: a comment cannot be pinned to it, which is
//! the safe failure. The first tag that cannot be proven stops all later positions (`broken`).
//!
//! The end of an element follows parse5: the end tag's end when the matching end tag closes
//! it, otherwise the start of the token that popped it, otherwise the end of the input.
use html5ever::{
    buffer_queue::BufferQueue,
    tendril::StrTendril,
    tokenizer::{TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts},
    tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeBuilder, TreeBuilderOpts, TreeSink},
    Attribute, ExpandedName, QualName,
};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::{borrow::Cow, cell::RefCell, collections::HashMap, rc::Rc};

/// Largest document the comment services parse (TS `INSTRUMENT_MAX_BYTES`).
pub const MAX_BYTES: usize = 5 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct Loc {
    pub start_byte: usize,
    pub start_unit: usize,
    pub tag_end: usize,
    pub end: Option<usize>,
    /// Where the explicit end tag that closed the element begins (TS `endTag.startOffset`).
    pub end_tag_start: Option<usize>,
}

pub struct HtmlSource {
    pub dom: RcDom,
    /// Located elements by node address.
    locs: HashMap<usize, (Loc, Handle)>,
    /// Located elements by the UTF-16 offset of their start tag (the canvas's `data-ppm-id`).
    starts: HashMap<usize, Handle>,
    /// Why positions stopped being trusted, if they did (an outstanding parity issue).
    #[cfg(test)]
    pub broken: Option<String>,
}

pub fn addr(h: &Handle) -> usize {
    Rc::as_ptr(h) as usize
}

impl HtmlSource {
    /// The located position of a node of `dom`, when it has one.
    pub fn loc_of(&self, h: &Handle) -> Option<Loc> {
        self.locs.get(&addr(h)).map(|(l, _)| *l)
    }
    pub fn element_at(&self, unit: usize) -> Option<(&Handle, Loc)> {
        let h = self.starts.get(&unit)?;
        Some((h, self.locs.get(&addr(h))?.0))
    }
}

struct TagAt {
    kind: TagKind,
    name: String,
    start_byte: usize,
    start_unit: usize,
    end_byte: usize,
}

#[derive(Default)]
struct State {
    text: String,
    fed: (usize, usize),
    last_end: (usize, usize),
    tag: Option<TagAt>,
    /// Where the current non-tag token began (the previous token's end).
    token_start: usize,
    eof: bool,
    broken: Option<String>,
    own: Option<Handle>,
    locs: HashMap<usize, (Loc, Handle)>,
    order: Vec<Handle>,
}

type Shared = Rc<RefCell<State>>;

fn delimiter(b: Option<&u8>) -> bool {
    matches!(b, Some(b'\t' | b'\n' | 0x0c | b'\r' | b' ' | b'/' | b'>'))
}

impl State {
    /// The tag token that was just emitted, located and verified against the source.
    fn locate(&mut self, kind: TagKind, name: &str) {
        self.tag = None;
        if self.broken.is_some() {
            return;
        }
        let bytes = self.text.as_bytes();
        let end = self.fed.0;
        let (le_b, le_u) = self.last_end;
        // The LF of a CRLF is swallowed by the tokenizer without a token, so the previous token
        // can end one character before the tag that follows it (`shift` +1) as well as after it.
        for shift in [0isize, -1, 1] {
            let (Some(start), Some(unit)) = (le_b.checked_add_signed(shift), le_u.checked_add_signed(shift)) else { continue };
            if shift == 1 && !(bytes.get(le_b) == Some(&b'\n') && le_b > 0 && bytes.get(le_b - 1) == Some(&b'\r')) {
                continue;
            }
            let at = start + usize::from(kind == TagKind::EndTag) + 1;
            let ok = end > at
                && bytes.get(start) == Some(&b'<')
                && (kind == TagKind::StartTag || bytes.get(start + 1) == Some(&b'/'))
                && bytes
                    .get(at..at + name.len())
                    .is_some_and(|b| b.eq_ignore_ascii_case(name.as_bytes()))
                && delimiter(bytes.get(at + name.len()))
                && bytes[end - 1] == b'>';
            if ok {
                self.tag = Some(TagAt {
                    kind,
                    name: name.to_owned(),
                    start_byte: start,
                    start_unit: unit,
                    end_byte: end,
                });
                return;
            }
        }
        self.broken = Some(format!(
            "no source position for <{}{name}> ending at byte {end}",
            if kind == TagKind::EndTag { "/" } else { "" }
        ));
    }
    fn own_created(&mut self, name: &str, node: &Handle) {
        let Some(tag) = self.tag.as_ref().filter(|t| t.kind == TagKind::StartTag) else { return };
        // The parser reads `<image>` as `<img>`; everything else keeps its name.
        if tag.name != name && !(tag.name == "image" && name == "img") {
            return;
        }
        // The token's own element is created last: anything created earlier under the same
        // name is a clone made while reconstructing formatting elements, and has no tag.
        if let Some(previous) = self.own.replace(node.clone()) {
            self.locs.remove(&addr(&previous));
            self.order.retain(|h| !Rc::ptr_eq(h, &previous));
        }
        let loc = Loc {
            start_byte: tag.start_byte,
            start_unit: tag.start_unit,
            tag_end: tag.end_byte,
            end: None,
            end_tag_start: None,
        };
        self.locs.insert(addr(node), (loc, node.clone()));
        self.order.push(node.clone());
    }
    fn popped(&mut self, node: &Handle) {
        let Some(name) = local(node) else { return };
        let (at, ends) = match &self.tag {
            Some(t) => (
                t.start_byte,
                (t.kind == TagKind::EndTag && t.name == name).then_some((t.end_byte, t.start_byte)),
            ),
            None => (self.token_start, None),
        };
        if let Some((loc, _)) = self.locs.get_mut(&addr(node)) {
            if loc.end.is_none() {
                loc.end = Some(ends.map_or(at, |e| e.0));
                loc.end_tag_start = ends.map(|e| e.1);
            }
        }
    }
    /// `</body>` and `</html>` close their element without popping it.
    fn close_named(&mut self, name: &str) {
        let Some(t) = &self.tag else { return };
        if t.kind != TagKind::EndTag || t.name != name {
            return;
        }
        let (end, start) = (t.end_byte, t.start_byte);
        for h in &self.order {
            if local(h).as_deref() == Some(name) {
                if let Some((loc, _)) = self.locs.get_mut(&addr(h)) {
                    if loc.end.is_none() {
                        loc.end = Some(end);
                        loc.end_tag_start = Some(start);
                    }
                    return;
                }
            }
        }
    }
}

fn local(node: &Handle) -> Option<String> {
    match &node.data {
        NodeData::Element { name, .. } => Some(name.local.to_ascii_lowercase().to_string()),
        _ => None,
    }
}

/// `RcDom` that reports element creation and pops to the shared state.
struct Rec {
    dom: RcDom,
    st: Shared,
}

impl TreeSink for Rec {
    type Handle = Handle;
    type Output = RcDom;
    type ElemName<'a> = ExpandedName<'a>;
    fn finish(self) -> RcDom {
        self.dom
    }
    fn parse_error(&self, msg: Cow<'static, str>) {
        self.dom.parse_error(msg)
    }
    fn get_document(&self) -> Handle {
        self.dom.get_document()
    }
    fn elem_name<'a>(&'a self, target: &'a Handle) -> ExpandedName<'a> {
        self.dom.elem_name(target)
    }
    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> Handle {
        let local = name.local.to_ascii_lowercase().to_string();
        let node = self.dom.create_element(name, attrs, flags);
        self.st.borrow_mut().own_created(&local, &node);
        node
    }
    fn create_comment(&self, text: StrTendril) -> Handle {
        self.dom.create_comment(text)
    }
    fn create_pi(&self, target: StrTendril, data: StrTendril) -> Handle {
        self.dom.create_pi(target, data)
    }
    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        self.dom.append(parent, child)
    }
    fn append_based_on_parent_node(&self, element: &Handle, prev: &Handle, child: NodeOrText<Handle>) {
        self.dom.append_based_on_parent_node(element, prev, child)
    }
    fn append_doctype_to_document(&self, n: StrTendril, p: StrTendril, s: StrTendril) {
        self.dom.append_doctype_to_document(n, p, s)
    }
    fn mark_script_already_started(&self, node: &Handle) {
        self.dom.mark_script_already_started(node)
    }
    fn pop(&self, node: &Handle) {
        self.st.borrow_mut().popped(node);
        self.dom.pop(node)
    }
    fn get_template_contents(&self, target: &Handle) -> Handle {
        self.dom.get_template_contents(target)
    }
    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        self.dom.same_node(x, y)
    }
    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.dom.set_quirks_mode(mode)
    }
    fn append_before_sibling(&self, sibling: &Handle, new_node: NodeOrText<Handle>) {
        self.dom.append_before_sibling(sibling, new_node)
    }
    fn add_attrs_if_missing(&self, target: &Handle, attrs: Vec<Attribute>) {
        self.dom.add_attrs_if_missing(target, attrs)
    }
    fn associate_with_form(&self, t: &Handle, f: &Handle, n: (&Handle, Option<&Handle>)) {
        self.dom.associate_with_form(t, f, n)
    }
    fn remove_from_parent(&self, target: &Handle) {
        self.dom.remove_from_parent(target)
    }
    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        self.dom.reparent_children(node, new_parent)
    }
    fn is_mathml_annotation_xml_integration_point(&self, h: &Handle) -> bool {
        self.dom.is_mathml_annotation_xml_integration_point(h)
    }
    fn set_current_line(&self, line: u64) {
        self.dom.set_current_line(line)
    }
    fn allow_declarative_shadow_roots(&self, parent: &Handle) -> bool {
        self.dom.allow_declarative_shadow_roots(parent)
    }
    fn attach_declarative_shadow(&self, l: &Handle, t: &Handle, a: &[Attribute]) -> bool {
        self.dom.attach_declarative_shadow(l, t, a)
    }
    fn maybe_clone_an_option_into_selectedcontent(&self, option: &Handle) {
        self.dom.maybe_clone_an_option_into_selectedcontent(option)
    }
}

/// Passes every token to the tree builder after noting where it came from.
struct Probe {
    inner: TreeBuilder<Handle, Rec>,
    st: Shared,
}

impl TokenSink for Probe {
    type Handle = Handle;
    fn process_token(&self, token: Token, line: u64) -> TokenSinkResult<Handle> {
        let positioned = !matches!(token, Token::ParseError(_));
        {
            let mut s = self.st.borrow_mut();
            s.token_start = s.last_end.0;
            s.own = None;
            match &token {
                Token::TagToken(t) => {
                    let name = t.name.to_ascii_lowercase();
                    s.locate(t.kind, &name);
                }
                Token::EOFToken => {
                    s.tag = None;
                    s.eof = true;
                }
                _ => s.tag = None,
            }
        }
        let result = self.inner.process_token(token, line);
        let mut s = self.st.borrow_mut();
        if let Some(t) = &s.tag {
            if t.kind == TagKind::EndTag && matches!(t.name.as_str(), "body" | "html") {
                let name = t.name.clone();
                s.close_named(&name);
            }
        }
        if positioned {
            s.last_end = s.fed;
        }
        result
    }
    fn end(&self) {
        self.inner.end()
    }
    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.inner.adjusted_current_node_present_but_not_in_html_namespace()
    }
}

/// `text` is the BOM-less source, at most [`MAX_BYTES`].
pub fn parse(text: &str) -> HtmlSource {
    let st: Shared = Rc::new(RefCell::new(State {
        text: text.to_owned(),
        ..Default::default()
    }));
    let sink = Rec {
        dom: RcDom::default(),
        st: st.clone(),
    };
    let builder = TreeBuilder::new(sink, TreeBuilderOpts::default());
    let tokenizer = Tokenizer::new(
        Probe {
            inner: builder,
            st: st.clone(),
        },
        TokenizerOpts::default(),
    );
    let queue = BufferQueue::default();
    for c in text.chars() {
        {
            let mut s = st.borrow_mut();
            s.fed.0 += c.len_utf8();
            s.fed.1 += c.len_utf16();
        }
        queue.push_back(StrTendril::from_char(c));
        while !matches!(tokenizer.feed(&queue), html5ever::TokenizerResult::Done) {}
    }
    {
        let mut s = st.borrow_mut();
        s.token_start = s.last_end.0;
    }
    tokenizer.end();
    let probe = tokenizer.sink;
    let dom = probe.inner.sink.dom_take();
    let mut s = st.borrow_mut();
    let mut locs = std::mem::take(&mut s.locs);
    // Still open at the end of the input: parse5 ends them there.
    for (loc, _) in locs.values_mut() {
        // Never on the stack (void and self-closing elements) means the start tag is all there is.
        let end = loc.end.unwrap_or(loc.tag_end);
        loc.end = Some(end.max(loc.tag_end));
    }
    let starts = locs
        .values()
        .map(|(l, h)| (l.start_unit, h.clone()))
        .collect();
    HtmlSource {
        dom,
        locs,
        starts,
        #[cfg(test)]
        broken: s.broken.clone(),
    }
}

impl Rec {
    fn dom_take(self) -> RcDom {
        self.dom
    }
}
