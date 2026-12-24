use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    fmt, io,
    iter::FusedIterator,
    rc::{Rc, Weak},
};

use as_variant::as_variant;
use html5ever::{
    Attribute, LocalName, ParseOpts, QualName, local_name, ns, parse_fragment,
    serialize::{Serialize, SerializeOpts, Serializer, TraversalScope, serialize},
    tendril::{StrTendril, TendrilSink},
    tree_builder::{NodeOrText, TreeSink},
};
use tracing::debug;

#[cfg(feature = "matrix")]
pub mod matrix;

use crate::SanitizerConfig;

/// Parser and serializer resource limits for [`Html`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::exhaustive_structs)]
pub struct Limits {
    /// Maximum input HTML length in bytes.
    pub max_input_bytes: usize,
    /// Maximum number of attributes allowed on any single start or end tag.
    pub max_attributes: usize,
    /// Maximum number of DOM nodes created during parsing.
    pub max_nodes: usize,
    /// Maximum element nesting depth below the document root.
    pub max_depth: u32,
    /// Maximum serialized HTML output length in bytes.
    pub max_output_bytes: usize,
}

impl Limits {
    /// Default limits for Matrix formatted message HTML.
    pub const DEFAULT: Self = Self {
        max_input_bytes: 128 * 1024,
        max_attributes: 64,
        max_nodes: 4_096,
        max_depth: 128,
        max_output_bytes: 128 * 1024,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Chunk size fed to `html5ever` so parsing stops promptly once limits are reached.
const PARSE_CHUNK_BYTES: usize = 512;

/// An HTML fragment.
///
/// To get the serialized HTML, use its `Display` implementation. Due to the fact that the HTML is
/// parsed, note that malformed HTML and comments will be stripped from the output.
#[derive(Debug)]
pub struct Html {
    document: NodeRef,
    limits: Limits,
    nodes: Cell<usize>,
    exceeded: Rc<Cell<bool>>,
    /// Reusable detached non-element node returned for comments and processing instructions once
    /// a limit is exceeded.
    other_sentinel: NodeRef,
}

impl Html {
    /// Construct a new `Html` by parsing the given string with [`Limits::DEFAULT`].
    ///
    /// This is infallible, any error encountered while parsing the HTML is logged with
    /// `tracing::debug!`.
    pub fn parse(string: &str) -> Self {
        Self::parse_with_limits(string, Limits::DEFAULT)
    }

    /// Construct a new `Html` by parsing the given string with explicit [`Limits`].
    ///
    /// If any limit is exceeded, parsing stops early and an empty `Html` with
    /// [`Self::limits_exceeded()`] returning `true` is returned.
    pub fn parse_with_limits(string: &str, limits: Limits) -> Self {
        if string.len() > limits.max_input_bytes
            || exceeds_tag_attribute_limit(string, limits.max_attributes)
        {
            return Self::empty_exceeded(limits);
        }

        let sink = Self::with_limits(limits);
        let exceeded = Rc::clone(&sink.exceeded);
        let document = sink.document.clone();
        let mut parser = parse_fragment(
            sink,
            ParseOpts::default(),
            QualName::new(None, ns!(html), local_name!("div")),
            Vec::new(),
            true,
        );

        let mut rest = string;
        while !rest.is_empty() {
            let (chunk, tail) = next_chunk(rest);
            parser.process(chunk.into());
            if exceeded.get() {
                clear_tree(&document);
                drop(parser);
                return Self::empty_exceeded(limits);
            }
            rest = tail;
        }

        let html = parser.finish();
        if html.limits_exceeded() {
            clear_tree(&html.document);
            return Self::empty_exceeded(limits);
        }
        html
    }

    /// Whether parsing or serialization hit the configured [`Limits`].
    pub fn limits_exceeded(&self) -> bool {
        self.exceeded.get()
    }

    fn with_limits(limits: Limits) -> Self {
        Self {
            document: NodeRef::new(NodeData::Document),
            limits,
            nodes: Cell::new(0),
            exceeded: Rc::new(Cell::new(false)),
            other_sentinel: NodeRef::new(NodeData::Other),
        }
    }

    fn empty_exceeded(limits: Limits) -> Self {
        let html = Self::with_limits(limits);
        let root = NodeRef::new(NodeData::Element(ElementData {
            name: QualName::new(None, ns!(html), local_name!("html")),
            attrs: RefCell::new(BTreeSet::new()),
        }));
        html.document.append_child(root);
        html.exceeded.set(true);
        html
    }

    fn take_node(&self) -> bool {
        if self.exceeded.get() {
            return false;
        }
        let next = self.nodes.get().saturating_add(1);
        if next > self.limits.max_nodes {
            self.exceeded.set(true);
            return false;
        }
        self.nodes.set(next);
        true
    }

    fn child_depth_for(parent: &NodeRef, child: &NodeRef) -> u32 {
        if matches!(parent.data(), NodeData::Document) {
            return 0;
        }
        let base = if is_document_root(parent) { 0 } else { parent.0.depth.get() };
        match child.data() {
            NodeData::Text(_) => base,
            _ => base.saturating_add(1),
        }
    }

    fn set_subtree_depth(&self, root: &NodeRef, target_depth: u32) -> bool {
        if target_depth > self.limits.max_depth {
            self.exceeded.set(true);
            return false;
        }
        if root.0.depth.get() == target_depth && !root.has_children() {
            return true;
        }
        let mut stack = vec![(root.clone(), target_depth)];
        while let Some((node, depth)) = stack.pop() {
            if depth > self.limits.max_depth {
                self.exceeded.set(true);
                return false;
            }
            node.0.depth.set(depth);
            for child in node.0.children.borrow().iter() {
                let next_depth = match child.data() {
                    NodeData::Text(_) => depth,
                    _ => depth.saturating_add(1),
                };
                if next_depth > self.limits.max_depth {
                    self.exceeded.set(true);
                    return false;
                }
                if child.0.depth.get() != next_depth {
                    stack.push((child.clone(), next_depth));
                }
            }
        }
        true
    }

    fn append_child_with_limit(&self, parent: &NodeRef, child: NodeRef) -> bool {
        if self.exceeded.get() {
            return false;
        }
        let depth = Self::child_depth_for(parent, &child);
        if !self.set_subtree_depth(&child, depth) {
            return false;
        }
        parent.append_child(child);
        true
    }

    fn insert_before_sibling_with_limit(&self, sibling: &NodeRef, new_node: NodeRef) -> bool {
        if self.exceeded.get() {
            return false;
        }
        let Some((parent, _)) = sibling.parent_and_index() else {
            return false;
        };
        let depth = Self::child_depth_for(&parent, &new_node);
        if !self.set_subtree_depth(&new_node, depth) {
            return false;
        }
        new_node.detach();
        let Some((parent, index)) = sibling.parent_and_index() else {
            return false;
        };
        new_node.0.parent.replace(Some(Rc::downgrade(&parent.0)));
        parent.0.children.borrow_mut().insert(index, new_node);
        true
    }

    /// Sanitize this HTML according to the Matrix specification.
    ///
    /// This is equivalent to calling [`Self::sanitize_with()`] with a `config` value of
    /// `SanitizerConfig::compat().remove_reply_fallback()`.
    pub fn sanitize(&self) {
        let config = SanitizerConfig::compat().remove_reply_fallback();
        self.sanitize_with(&config);
    }

    /// Sanitize this HTML according to the given configuration.
    pub fn sanitize_with(&self, config: &SanitizerConfig) {
        if self.limits_exceeded() {
            return;
        }
        config.clean(self);
    }

    /// Get the root node of the HTML.
    fn root(&self) -> NodeRef {
        self.document.first_child().expect("html should always have a root node")
    }

    /// Whether the root node of the HTML has children.
    pub fn has_children(&self) -> bool {
        if self.limits_exceeded() {
            return false;
        }
        self.root().has_children()
    }

    /// The first child node of the root node of the HTML.
    ///
    /// Returns `None` if the root node has no children.
    pub fn first_child(&self) -> Option<NodeRef> {
        if self.limits_exceeded() {
            return None;
        }
        self.root().first_child()
    }

    /// The last child node of the root node of the HTML .
    ///
    /// Returns `None` if the root node has no children.
    pub fn last_child(&self) -> Option<NodeRef> {
        if self.limits_exceeded() {
            return None;
        }
        self.root().last_child()
    }

    /// Iterate through the children of the root node of the HTML.
    pub fn children(&self) -> Children {
        if self.limits_exceeded() {
            return Children::new(None);
        }
        Children::new(self.first_child())
    }
}

impl Default for Html {
    fn default() -> Self {
        Self::with_limits(Limits::DEFAULT)
    }
}

impl Drop for Html {
    fn drop(&mut self) {
        clear_tree(&self.document);
    }
}

/// Linear quote-aware pre-scan that returns `true` if any possible start or end tag
/// carries more than `max_attributes` attributes before `html5ever` tokenizes the input.
///
/// Tracks the maximum attribute count across all inside-tag tokenizer states simultaneously
/// and starts a new candidate at every `<`, so rawtext/RCDATA elements, bogus comments,
/// declarations, and CDATA sections cannot desynchronize the scan from `html5ever`.
fn exceeds_tag_attribute_limit(input: &str, max_attributes: usize) -> bool {
    const TAG_OPEN: usize = 0;
    const END_TAG_OPEN: usize = 1;
    const TAG_NAME: usize = 2;
    const BEFORE_ATTR_NAME: usize = 3;
    const ATTR_NAME: usize = 4;
    const AFTER_ATTR_NAME: usize = 5;
    const BEFORE_ATTR_VALUE: usize = 6;
    const ATTR_VALUE_DOUBLE: usize = 7;
    const ATTR_VALUE_SINGLE: usize = 8;
    const ATTR_VALUE_UNQUOTED: usize = 9;
    const NUM_STATES: usize = 10;

    const fn is_html_space(b: u8) -> bool {
        matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
    }

    fn merge(next: &mut [Option<usize>; NUM_STATES], state: usize, count: usize) {
        next[state] = Some(next[state].map_or(count, |old| old.max(count)));
    }

    let mut cur = [None; NUM_STATES];

    for &b in input.as_bytes() {
        let mut next = [None; NUM_STATES];
        if b == b'<' {
            merge(&mut next, TAG_OPEN, 0);
        }

        if cur[TAG_OPEN].is_some() {
            if b == b'/' {
                merge(&mut next, END_TAG_OPEN, 0);
            } else if b.is_ascii_alphabetic() {
                merge(&mut next, TAG_NAME, 0);
            }
        }
        if cur[END_TAG_OPEN].is_some() && b.is_ascii_alphabetic() {
            merge(&mut next, TAG_NAME, 0);
        }
        if let Some(count) = cur[TAG_NAME] {
            if b == b'>' {
                // Tag ended cleanly.
            } else if is_html_space(b) || b == b'/' {
                merge(&mut next, BEFORE_ATTR_NAME, count);
            } else {
                merge(&mut next, TAG_NAME, count);
            }
        }
        if let Some(count) = cur[BEFORE_ATTR_NAME] {
            if b == b'>' {
                // Tag ended cleanly.
            } else if is_html_space(b) || b == b'/' {
                merge(&mut next, BEFORE_ATTR_NAME, count);
            } else {
                let c = count.saturating_add(1);
                if c > max_attributes {
                    return true;
                }
                merge(&mut next, ATTR_NAME, c);
            }
        }
        if let Some(count) = cur[ATTR_NAME] {
            if b == b'>' {
                // Tag ended cleanly.
            } else if b == b'=' {
                merge(&mut next, BEFORE_ATTR_VALUE, count);
            } else if b == b'/' {
                merge(&mut next, BEFORE_ATTR_NAME, count);
            } else if is_html_space(b) {
                merge(&mut next, AFTER_ATTR_NAME, count);
            } else {
                merge(&mut next, ATTR_NAME, count);
            }
        }
        if let Some(count) = cur[AFTER_ATTR_NAME] {
            if b == b'>' {
                // Tag ended cleanly.
            } else if b == b'=' {
                merge(&mut next, BEFORE_ATTR_VALUE, count);
            } else if b == b'/' {
                merge(&mut next, BEFORE_ATTR_NAME, count);
            } else if is_html_space(b) {
                merge(&mut next, AFTER_ATTR_NAME, count);
            } else {
                let c = count.saturating_add(1);
                if c > max_attributes {
                    return true;
                }
                merge(&mut next, ATTR_NAME, c);
            }
        }
        if let Some(count) = cur[BEFORE_ATTR_VALUE] {
            if b == b'>' {
                // Tag ended cleanly.
            } else if b == b'"' {
                merge(&mut next, ATTR_VALUE_DOUBLE, count);
            } else if b == b'\'' {
                merge(&mut next, ATTR_VALUE_SINGLE, count);
            } else if is_html_space(b) {
                merge(&mut next, BEFORE_ATTR_VALUE, count);
            } else {
                merge(&mut next, ATTR_VALUE_UNQUOTED, count);
            }
        }
        if let Some(count) = cur[ATTR_VALUE_DOUBLE] {
            if b == b'"' {
                merge(&mut next, BEFORE_ATTR_NAME, count);
            } else {
                merge(&mut next, ATTR_VALUE_DOUBLE, count);
            }
        }
        if let Some(count) = cur[ATTR_VALUE_SINGLE] {
            if b == b'\'' {
                merge(&mut next, BEFORE_ATTR_NAME, count);
            } else {
                merge(&mut next, ATTR_VALUE_SINGLE, count);
            }
        }
        if let Some(count) = cur[ATTR_VALUE_UNQUOTED] {
            if b == b'>' {
                // Tag ended cleanly.
            } else if is_html_space(b) {
                merge(&mut next, BEFORE_ATTR_NAME, count);
            } else {
                merge(&mut next, ATTR_VALUE_UNQUOTED, count);
            }
        }

        cur = next;
    }
    false
}

fn next_chunk(rest: &str) -> (&str, &str) {
    let cap = rest.len().min(PARSE_CHUNK_BYTES);
    let end = if let Some(gt) = rest.as_bytes()[..cap].iter().position(|&b| b == b'>') {
        gt + 1
    } else if cap == rest.len() {
        rest.len()
    } else {
        let mut at = cap;
        while at > 0 && !rest.is_char_boundary(at) {
            at -= 1;
        }
        if at == 0 { rest.len() } else { at }
    };
    rest.split_at(end)
}

fn is_document_root(node: &NodeRef) -> bool {
    node.0.is_root() && node.0.parent().is_some_and(|parent| matches!(parent.data(), NodeData::Document))
}

fn clear_tree(root: &NodeRef) {
    let mut stack = root.0.children.take();
    while let Some(node) = stack.pop() {
        node.0.parent.take();
        stack.extend(node.0.children.take());
    }
}

struct BoundedWriter {
    buf: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl BoundedWriter {
    fn new(limit: usize) -> Self {
        Self { buf: Vec::new(), limit, exceeded: false }
    }
}

impl io::Write for BoundedWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.exceeded || self.buf.len().saturating_add(data.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::other("html output limit exceeded"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl TreeSink for Html {
    type Handle = NodeRef;
    type Output = Self;
    type ElemName<'a> = html5ever::ExpandedName<'a>;

    fn finish(self) -> Self::Output {
        self
    }

    fn parse_error(&self, msg: std::borrow::Cow<'static, str>) {
        debug!("HTML parse error: {msg}");
    }

    fn get_document(&self) -> Self::Handle {
        self.document.clone()
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> html5ever::ExpandedName<'a> {
        target.as_element().expect("not an element").name.expanded()
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        _flags: html5ever::tree_builder::ElementFlags,
    ) -> Self::Handle {
        if !self.take_node() {
            // Keep the element name and identity distinct without retaining attributes so
            // html5ever finishes the current token cleanly before parsing stops.
            return NodeRef::new(NodeData::Element(ElementData {
                name,
                attrs: RefCell::new(BTreeSet::new()),
            }));
        }
        NodeRef::new(NodeData::Element(ElementData {
            name,
            attrs: RefCell::new(attrs.into_iter().collect()),
        }))
    }

    fn create_comment(&self, _text: StrTendril) -> Self::Handle {
        if !self.take_node() {
            return self.other_sentinel.clone();
        }
        NodeRef::new(NodeData::Other)
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> Self::Handle {
        if !self.take_node() {
            return self.other_sentinel.clone();
        }
        NodeRef::new(NodeData::Other)
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        if self.exceeded.get() {
            return;
        }
        match child {
            NodeOrText::AppendNode(node) => {
                if !self.append_child_with_limit(parent, node.clone()) {
                    clear_tree(&node);
                }
            }
            NodeOrText::AppendText(text) => {
                // If the previous sibling is also text, add this text to it.
                if let Some(prev_text) =
                    parent.last_child().as_ref().and_then(|sibling| sibling.as_text())
                {
                    prev_text.borrow_mut().push_tendril(&text);
                } else {
                    if !self.take_node() {
                        return;
                    }
                    let node = NodeRef::new(NodeData::Text(text.into()));
                    self.append_child_with_limit(parent, node);
                }
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        if self.exceeded.get() {
            return;
        }
        if element.0.parent.borrow().is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        target.clone()
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        Rc::ptr_eq(&x.0, &y.0)
    }

    fn set_quirks_mode(&self, _mode: html5ever::tree_builder::QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        if self.exceeded.get() {
            return;
        }
        match new_node {
            NodeOrText::AppendNode(node) => {
                if !self.insert_before_sibling_with_limit(sibling, node.clone()) {
                    clear_tree(&node);
                }
            }
            NodeOrText::AppendText(text) => {
                // If the previous sibling is also text, add this text to it.
                if let Some(prev_text) =
                    sibling.prev_sibling().as_ref().and_then(|prev_sibling| prev_sibling.as_text())
                {
                    prev_text.borrow_mut().push_tendril(&text);
                } else {
                    if !self.take_node() {
                        return;
                    }
                    let node = NodeRef::new(NodeData::Text(text.into()));
                    self.insert_before_sibling_with_limit(sibling, node);
                }
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<Attribute>) {
        if self.exceeded.get() {
            return;
        }
        if let Some(element) = target.as_element() {
            element.attrs.borrow_mut().extend(attrs);
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        if self.exceeded.get() {
            return;
        }
        target.detach();
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        if self.exceeded.get() || Rc::ptr_eq(&node.0, &new_parent.0) {
            return;
        }
        for child in node.0.children.take() {
            child.0.parent.take();
            if !self.append_child_with_limit(new_parent, child.clone()) {
                clear_tree(&child);
            }
        }
    }
}

impl Serialize for Html {
    fn serialize<S>(&self, serializer: &mut S, traversal_scope: TraversalScope) -> io::Result<()>
    where
        S: Serializer,
    {
        if self.limits_exceeded() {
            return Ok(());
        }
        match traversal_scope {
            TraversalScope::IncludeNode => {
                for child in self.children() {
                    child.serialize(serializer)?;
                }

                Ok(())
            }
            TraversalScope::ChildrenOnly(_) => Ok(()),
        }
    }
}

impl fmt::Display for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.limits_exceeded() {
            return Ok(());
        }
        let mut writer = BoundedWriter::new(self.limits.max_output_bytes);
        let result = serialize(
            &mut writer,
            self,
            SerializeOpts { traversal_scope: TraversalScope::IncludeNode, ..Default::default() },
        );
        if result.is_err() || writer.exceeded {
            self.exceeded.set(true);
            return Ok(());
        }

        if let Ok(text) = str::from_utf8(&writer.buf) {
            f.write_str(text)?;
        }

        Ok(())
    }
}

/// An HTML node.
#[derive(Debug)]
#[non_exhaustive]
struct Node {
    parent: RefCell<Option<Weak<Node>>>,
    children: RefCell<Vec<NodeRef>>,
    depth: Cell<u32>,
    data: NodeData,
}

impl Node {
    /// Constructs a new `NodeRef` with the given data.
    fn new(data: NodeData) -> Self {
        Self { parent: Default::default(), children: Default::default(), depth: Cell::new(0), data }
    }

    /// Returns the data of this `Node` if it is an Element (aka an HTML tag).
    fn as_element(&self) -> Option<&ElementData> {
        as_variant!(&self.data, NodeData::Element)
    }

    /// Returns the text content of this `Node`, if it is a `NodeData::Text`.
    fn as_text(&self) -> Option<&RefCell<StrTendril>> {
        as_variant!(&self.data, NodeData::Text)
    }

    /// Whether this is the root node of the HTML document.
    fn is_root(&self) -> bool {
        // The root node is the `html` element.
        matches!(&self.data, NodeData::Element(element_data) if element_data.name.local.as_bytes() == b"html")
    }

    /// The parent of this node, if any.
    fn parent(&self) -> Option<NodeRef> {
        self.parent.borrow().as_ref()?.upgrade().map(NodeRef)
    }
}

/// The data of a `Node`.
#[derive(Debug, Clone)]
#[allow(clippy::exhaustive_enums)]
pub enum NodeData {
    /// The root node of the `Html`.
    Document,

    /// A text node.
    Text(RefCell<StrTendril>),

    /// An HTML element (aka a tag).
    Element(ElementData),

    /// Other types (comment, processing instruction, …).
    Other,
}

/// The data of an HTML element.
#[derive(Debug, Clone)]
#[allow(clippy::exhaustive_structs)]
pub struct ElementData {
    /// The qualified name of the element.
    pub name: QualName,

    /// The attributes of the element.
    pub attrs: RefCell<BTreeSet<Attribute>>,
}

impl ElementData {
    /// Convert this element data to typed data as [suggested by the Matrix Specification][spec].
    ///
    /// [spec]: https://spec.matrix.org/v1.19/client-server-api/#mroommessage-msgtypes
    #[cfg(feature = "matrix")]
    pub fn to_matrix(&self) -> matrix::MatrixElementData {
        matrix::MatrixElementData::parse(&self.name, &self.attrs.borrow())
    }
}

/// A reference to an HTML node.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct NodeRef(Rc<Node>);

impl NodeRef {
    /// Constructs a new `NodeRef` with the given data.
    fn new(data: NodeData) -> Self {
        Self(Node::new(data).into())
    }

    /// Detach this node from the tree, if it has a parent.
    pub(crate) fn detach(&self) {
        if let Some((parent, index)) = self.parent_and_index() {
            parent.0.children.borrow_mut().remove(index);
            self.0.parent.take();
        }
    }

    /// Append the given child node to this node.
    ///
    /// The child node is detached from its previous position.
    fn append_child(&self, child: NodeRef) {
        child.detach();

        child.0.parent.replace(Some(Rc::downgrade(&self.0)));
        self.0.children.borrow_mut().push(child);
    }

    /// If this node has a parent, get it and the node's position in the parent's children.
    fn parent_and_index(&self) -> Option<(NodeRef, usize)> {
        let parent = self.0.parent()?;
        let i = parent
            .0
            .children
            .borrow()
            .iter()
            .position(|child| Rc::ptr_eq(&child.0, &self.0))
            .expect("child should be in parent's children");
        Some((parent, i))
    }

    /// Insert this node before the given sibling.
    ///
    /// This node is detached from its previous position.
    pub(crate) fn insert_before_sibling(&self, sibling: &NodeRef) {
        self.detach();

        let (parent, index) = sibling.parent_and_index().expect("sibling should have parent");

        self.0.parent.replace(Some(Rc::downgrade(&parent.0)));
        parent.0.children.borrow_mut().insert(index, self.clone());
    }

    /// Constructs a new element `NodeRef` with the same data as this one, but with a different
    /// element name and use it to replace this one in the parent.
    ///
    /// Panics if this node is not in the tree and is not an element node.
    pub(crate) fn replace_with_element_name(self, name: LocalName) -> NodeRef {
        let mut element_data = self.as_element().unwrap().clone();
        element_data.name.local = name;

        let new_node = NodeRef::new(NodeData::Element(element_data));
        new_node.0.depth.set(self.0.depth.get());

        for child in self.children() {
            new_node.append_child(child);
        }

        new_node.insert_before_sibling(&self);
        self.detach();

        new_node
    }

    /// The data of the node.
    pub fn data(&self) -> &NodeData {
        &self.0.data
    }

    /// Returns the data of this `Node` if it is an Element (aka an HTML tag).
    pub fn as_element(&self) -> Option<&ElementData> {
        self.0.as_element()
    }

    /// Returns the text content of this `Node`, if it is a `NodeData::Text`.
    pub fn as_text(&self) -> Option<&RefCell<StrTendril>> {
        self.0.as_text()
    }

    /// The parent node of this node.
    ///
    /// Returns `None` if the parent is the root node.
    pub fn parent(&self) -> Option<NodeRef> {
        let parent = self.0.parent()?;

        // We don't want users to be able to navigate to the root.
        if parent.0.is_root() {
            return None;
        }

        Some(parent)
    }

    /// The next sibling node of this node.
    ///
    /// Returns `None` if this is the last of its siblings.
    pub fn next_sibling(&self) -> Option<NodeRef> {
        let (parent, index) = self.parent_and_index()?;
        let index = index.checked_add(1)?;
        parent.0.children.borrow().get(index).cloned()
    }

    /// The previous sibling node of this node.
    ///
    /// Returns `None` if this is the first of its siblings.
    pub fn prev_sibling(&self) -> Option<NodeRef> {
        let (parent, index) = self.parent_and_index()?;
        let index = index.checked_sub(1)?;
        parent.0.children.borrow().get(index).cloned()
    }

    /// Whether this node has children.
    pub fn has_children(&self) -> bool {
        !self.0.children.borrow().is_empty()
    }

    /// The first child node of this node.
    ///
    /// Returns `None` if this node has no children.
    pub fn first_child(&self) -> Option<NodeRef> {
        self.0.children.borrow().first().cloned()
    }

    /// The last child node of this node.
    ///
    /// Returns `None` if this node has no children.
    pub fn last_child(&self) -> Option<NodeRef> {
        self.0.children.borrow().last().cloned()
    }

    /// Get an iterator through the children of this node.
    pub fn children(&self) -> Children {
        Children::new(self.first_child())
    }

    pub(crate) fn serialize<S>(&self, serializer: &mut S) -> io::Result<()>
    where
        S: Serializer,
    {
        match self.data() {
            NodeData::Element(data) => {
                serializer.start_elem(
                    data.name.clone(),
                    data.attrs.borrow().iter().map(|attr| (&attr.name, &*attr.value)),
                )?;

                for child in self.children() {
                    child.serialize(serializer)?;
                }

                serializer.end_elem(data.name.clone())?;

                Ok(())
            }
            NodeData::Document => {
                for child in self.children() {
                    child.serialize(serializer)?;
                }

                Ok(())
            }
            NodeData::Text(text) => serializer.write_text(&text.borrow()),
            _ => Ok(()),
        }
    }
}

/// An iterator through the children of a node.
///
/// Can be constructed with [`Html::children()`] or [`NodeRef::children()`].
#[derive(Debug, Clone)]
pub struct Children {
    next: Option<NodeRef>,
}

impl Children {
    /// Construct a `Children` starting from the given node.
    fn new(start_node: Option<NodeRef>) -> Self {
        Self { next: start_node }
    }
}

impl Iterator for Children {
    type Item = NodeRef;

    fn next(&mut self) -> Option<Self::Item> {
        let next = self.next.take()?;
        self.next = next.next_sibling();
        Some(next)
    }
}

impl FusedIterator for Children {}

#[cfg(test)]
mod tests {
    use super::{Html, Limits, NodeData, NodeRef, clear_tree};
    use crate::{HtmlSanitizerMode, RemoveReplyFallback, SanitizerConfig, sanitize_html_with_limits};

    #[test]
    fn sanity() {
        let html = "\
            <h1>Title</h1>\
            <div>\
                <p>This is some <em>text</em></p>\
            </div>\
        ";
        assert_eq!(Html::parse(html).to_string(), html);

        assert_eq!(Html::parse("").to_string(), "");
    }

    #[test]
    fn input_limit_rejects_before_parsing() {
        let limits = Limits {
            max_input_bytes: 16,
            max_attributes: 8,
            max_nodes: 32,
            max_depth: 16,
            max_output_bytes: 128,
        };
        let html = Html::parse_with_limits("<p>hello world from test</p>", limits);
        assert!(html.limits_exceeded());
        assert_eq!(html.to_string(), "");
        assert!(!html.has_children());
        assert!(html.first_child().is_none());
        assert!(html.last_child().is_none());
        assert!(html.children().next().is_none());
        html.sanitize_with(&SanitizerConfig::compat());
        assert_eq!(
            sanitize_html_with_limits(
                "<p>hello world from test</p>",
                HtmlSanitizerMode::Compat,
                RemoveReplyFallback::Yes,
                limits,
            ),
            ""
        );
    }

    #[test]
    fn attribute_limit_rejects_excess_attributes_and_allows_multiword_quoted_values() {
        let limits = Limits {
            max_input_bytes: 256,
            max_attributes: 3,
            max_nodes: 32,
            max_depth: 16,
            max_output_bytes: 256,
        };

        // Quoted attribute values with many words, `>`, `<`, `=`, `/` count as one attribute each.
        let quoted_ok = concat!(
            r#"<a title="one two three four five six > seven < eight = nine / ten" "#,
            r#"data-mx-maths="a + b > c and d < e" "#,
            r#"href="https://example.org/a/b/c">x</a>"#,
        );
        let ok = Html::parse_with_limits(quoted_ok, limits);
        assert!(!ok.limits_exceeded());
        assert_eq!(
            ok.to_string(),
            concat!(
                r#"<a data-mx-maths="a + b &gt; c and d &lt; e" "#,
                r#"href="https://example.org/a/b/c" "#,
                r#"title="one two three four five six &gt; seven &lt; eight = nine / ten">x</a>"#,
            )
        );

        // Unquoted URL with slashes also counts as one attribute.
        let unquoted = "<a href=https://example.org/a/b/c/d title='a b c d' rel=nofollow>x</a>";
        assert!(!Html::parse_with_limits(unquoted, limits).limits_exceeded());

        // Tag-like text inside a quoted value or comment stays accepted when below the cap.
        let tag_in_quote = r#"<a title="see <x p q> here" href="https://example.org">x</a>"#;
        assert!(!Html::parse_with_limits(tag_in_quote, limits).limits_exceeded());
        let in_comment = "<!-- <div a b> --><b>ok</b>";
        assert!(!Html::parse_with_limits(in_comment, limits).limits_exceeded());

        // Over-limit tags are caught even after unclosed quotes inside rawtext/RCDATA
        // elements, bogus comments, declarations, or CDATA sections.
        for over in [
            r#"<div a="1" b="2" c="3" d="4">x</div>"#,
            r#"<div a="1"b="2"c="3"d="4">x</div>"#,
            "<div a b c d>x</div>",
            "<div a/b/c/d>x</div>",
            "</div a='1' b='2' c='3' d='4'>",
            "<!--><div a b c d>x</div>",
            "<!---><div a b c d>x</div>",
            "<!-- c --!><div a b c d>x</div>",
            r#"<title><x a="</title><div a b c d>x</div>"#,
            r#"<textarea><x a="</textarea><div a b c d>x</div>"#,
            r#"<style><x a="</style><div a b c d>x</div>"#,
            r#"<script><x a="</script><div a b c d>x</div>"#,
            r#"<xmp><x a="</xmp><div a b c d>x</div>"#,
            r#"<iframe><x a="</iframe><div a b c d>x</div>"#,
            r#"<noembed><x a="</noembed><div a b c d>x</div>"#,
            r#"<noframes><x a="</noframes><div a b c d>x</div>"#,
            r#"<plaintext><x a="<div a b c d>x</div>"#,
            r#"<!bogus <x a="><div a b c d>x</div>"#,
            r#"<?pi <x a="><div a b c d>x</div>"#,
            r#"</1 <x a="><div a b c d>x</div>"#,
            r#"<svg><![CDATA[<x a="]]><div a b c d>x</div></svg>"#,
        ] {
            let html = Html::parse_with_limits(over, limits);
            assert!(html.limits_exceeded(), "{over}");
            assert_eq!(html.to_string(), "", "{over}");
        }
    }

    #[test]
    fn node_limit_stops_active_formatting_reconstruction() {
        let limits = Limits {
            max_input_bytes: 128,
            max_attributes: 8,
            max_nodes: 10,
            max_depth: 16,
            max_output_bytes: 256,
        };
        let input = "<p><b><i>a</p><p>b</p><p>c</p><p>d</p>";
        let html = Html::parse_with_limits(input, limits);
        assert!(html.limits_exceeded());
        assert_eq!(html.to_string(), "");
        assert_eq!(
            sanitize_html_with_limits(
                input,
                HtmlSanitizerMode::Compat,
                RemoveReplyFallback::Yes,
                limits,
            ),
            ""
        );

        let tight = Limits { max_nodes: 3, ..limits };
        for edge in ["</p></p></p></p>", "<b><i><a>x</b>y</i>z</a>"] {
            let html = Html::parse_with_limits(edge, tight);
            assert!(html.limits_exceeded(), "{edge}");
            assert_eq!(html.to_string(), "", "{edge}");
        }
    }

    #[test]
    fn depth_limit_rejects_nested_elements() {
        let limits = Limits {
            max_input_bytes: 128,
            max_attributes: 8,
            max_nodes: 32,
            max_depth: 4,
            max_output_bytes: 256,
        };
        let input = "<b><b><b><b><b><b>hi</b></b></b></b></b></b>";
        let html = Html::parse_with_limits(input, limits);
        assert!(html.limits_exceeded());
        assert_eq!(html.to_string(), "");

        let within = "<b><b><b><b>hi</b></b></b></b>";
        let ok = Html::parse_with_limits(within, limits);
        assert!(!ok.limits_exceeded());
        assert_eq!(ok.to_string(), within);
    }

    #[test]
    fn output_limit_returns_empty_string() {
        let limits = Limits {
            max_input_bytes: 128,
            max_attributes: 8,
            max_nodes: 32,
            max_depth: 16,
            max_output_bytes: 40,
        };
        let input = r#"<p><a href="https://example.org/abcdef">x</a></p><p>y</p><p>z</p>"#;
        let html = Html::parse_with_limits(input, limits);
        assert!(!html.limits_exceeded());
        assert_eq!(html.to_string(), "");
        assert!(html.limits_exceeded());
        assert_eq!(
            sanitize_html_with_limits(
                input,
                HtmlSanitizerMode::Compat,
                RemoveReplyFallback::Yes,
                limits,
            ),
            ""
        );
    }

    #[test]
    fn clear_tree_detaches_nested_chain_iteratively() {
        let root = NodeRef::new(NodeData::Document);
        let mut parent = root.clone();
        let mut nodes = Vec::new();
        for _ in 0..32 {
            let child = NodeRef::new(NodeData::Other);
            parent.append_child(child.clone());
            parent = child.clone();
            nodes.push(child);
        }
        clear_tree(&root);
        assert!(!root.has_children());
        for node in nodes {
            assert!(!node.has_children());
            assert!(node.parent().is_none());
        }
    }

    #[test]
    fn normal_html_within_limits_matches_upstream_output() {
        let limits = Limits {
            max_input_bytes: 128,
            max_attributes: 8,
            max_nodes: 32,
            max_depth: 8,
            max_output_bytes: 128,
        };
        let input = r#"<p>Hello <b>world</b> <a href="https://example.org">link</a></p>"#;
        let html = Html::parse_with_limits(input, limits);
        assert!(!html.limits_exceeded());
        html.sanitize_with(&SanitizerConfig::compat().remove_reply_fallback());
        assert_eq!(html.to_string(), input);
    }

    #[test]
    fn strict_mode_depth_remove_still_works_under_default_limits() {
        let config = SanitizerConfig::strict();
        let nested: String = std::iter::repeat_n("<div>", 100)
            .chain(Some("<span>deep</span>ok"))
            .chain(std::iter::repeat_n("</div>", 100))
            .collect();
        let html = Html::parse(&nested);
        assert!(!html.limits_exceeded());
        html.sanitize_with(&config);
        let out = html.to_string();
        assert!(out.contains("ok"));
        assert!(!out.contains("deep"));
    }

    #[test]
    fn allowed_schemes_are_checked_regardless_of_other_attributes() {
        let config = SanitizerConfig::compat();
        for disallowed in [
            r#"<a class="note" href="example:target">link</a>"#,
            r#"<a href="example:target" class="note">link</a>"#,
            r#"<a title="note" href="example:target">link</a>"#,
            r#"<a href="example:target" title="note">link</a>"#,
        ] {
            let html = Html::parse(disallowed);
            html.sanitize_with(&config);
            assert_eq!(html.to_string(), "link", "{disallowed}");
        }
        for allowed in [
            r#"<a class="note" href="https://example.org">link</a>"#,
            r#"<a href="https://example.org" class="note">link</a>"#,
            r#"<a title="note" href="https://example.org">link</a>"#,
            r#"<a href="https://example.org" title="note">link</a>"#,
        ] {
            let html = Html::parse(allowed);
            html.sanitize_with(&config);
            assert_eq!(
                html.to_string(),
                r#"<a href="https://example.org">link</a>"#,
                "{allowed}"
            );
        }
        for bad_img in [
            r#"<img alt="pic" src="https://example.org/pic.png">"#,
            r#"<img src="https://example.org/pic.png" alt="pic">"#,
        ] {
            let html = Html::parse(bad_img);
            html.sanitize_with(&config);
            assert_eq!(html.to_string(), "", "{bad_img}");
        }
        let ok_img = r#"<img alt="pic" src="mxc://example.org/pic">"#;
        let html = Html::parse(ok_img);
        html.sanitize_with(&config);
        assert_eq!(html.to_string(), ok_img);
    }
}
