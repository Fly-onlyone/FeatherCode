use anyhow::{Context as _, Result, anyhow, bail, ensure};
use roxmltree::{Document, Node};
use std::ops::Range;

const INDENT: &str = "  ";
const BYTE_ORDER_MARK: char = '\u{feff}';
const DECLARATION: &str = r#"<?xml version="1.0" encoding="UTF-8"?>"#;
const CHARACTER_DATA_START: &str = "<![CDATA[";
const CHARACTER_DATA_END: &str = "]]>";

/// The text of one `.idea` file. Every operation replaces byte ranges of that text and parses the
/// result before keeping it, so bytes outside the replaced ranges cannot change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdeaDocument {
    text: String,
}

/// The position of an element, as the index among element siblings at each level below the root.
/// Adding or removing an element moves the paths of the elements after it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ElementPath(Vec<usize>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextForm {
    Escaped,
    CharacterData,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewElement {
    name: String,
    attributes: Vec<(String, String)>,
    content: Content,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Content {
    Empty,
    Children(Vec<NewElement>),
    Text(String, TextForm),
}

struct Replacement {
    range: Range<usize>,
    text: String,
}

struct StartTag {
    name_end: usize,
    attributes: Vec<SourceAttribute>,
    end: usize,
    self_closing: bool,
}

struct SourceAttribute {
    name: Range<usize>,
    value: Range<usize>,
    quote: char,
}

impl ElementPath {
    pub fn root() -> Self {
        Self::default()
    }

    pub fn of(element: Node) -> Self {
        let mut indices: Vec<usize> = element
            .ancestors()
            .filter(|node| node.is_element() && node.parent_element().is_some())
            .map(|node| {
                node.prev_siblings()
                    .skip(1)
                    .filter(Node::is_element)
                    .count()
            })
            .collect();
        indices.reverse();
        Self(indices)
    }

    fn child(&self, index: usize) -> Self {
        let mut indices = self.0.clone();
        indices.push(index);
        Self(indices)
    }
}

impl NewElement {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            attributes: Vec::new(),
            content: Content::Empty,
        }
    }

    /// JetBrains writes `name` before every other attribute, wherever the caller adds it.
    pub fn attribute(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name: String = name.into();
        let index = if name == "name" {
            0
        } else {
            self.attributes.len()
        };
        self.attributes.insert(index, (name, value.into()));
        self
    }

    pub fn child(mut self, child: NewElement) -> Self {
        match &mut self.content {
            Content::Children(children) => children.push(child),
            _ => self.content = Content::Children(vec![child]),
        }
        self
    }

    pub fn text(mut self, text: impl Into<String>, form: TextForm) -> Self {
        let text: String = text.into();
        self.content = Content::Text(normalize_line_endings(&text), form);
        self
    }

    fn render(&self, indent: &str, line_ending: &str) -> String {
        let mut rendered = format!("<{}", self.name);
        for (name, value) in &self.attributes {
            rendered.push_str(&format!(" {name}=\"{}\"", escape_attribute(value, '"')));
        }
        match &self.content {
            Content::Children(children) if !children.is_empty() => {
                let child_indent = format!("{indent}{INDENT}");
                rendered.push('>');
                for child in children {
                    rendered.push_str(line_ending);
                    rendered.push_str(&child_indent);
                    rendered.push_str(&child.render(&child_indent, line_ending));
                }
                rendered.push_str(&format!("{line_ending}{indent}</{}>", self.name));
            }
            Content::Text(text, form) if !text.is_empty() => {
                rendered.push('>');
                rendered.push_str(&encode_text(text, *form, line_ending));
                rendered.push_str(&format!("</{}>", self.name));
            }
            _ => rendered.push_str(" />"),
        }
        rendered
    }

    fn matches(&self, node: Node) -> bool {
        if node.tag_name().name() != self.name
            || node.attributes().count() != self.attributes.len()
            || !self
                .attributes
                .iter()
                .all(|(name, value)| node.attribute(name.as_str()) == Some(value.as_str()))
        {
            return false;
        }
        let children: Vec<Node> = element_children(node).collect();
        match &self.content {
            Content::Empty => children.is_empty() && element_text(node).trim().is_empty(),
            Content::Children(expected) => {
                expected.len() == children.len()
                    && expected
                        .iter()
                        .zip(children)
                        .all(|(expected, child)| expected.matches(child))
            }
            Content::Text(text, _) => children.is_empty() && element_text(node) == *text,
        }
    }
}

impl IdeaDocument {
    pub fn parse(text: impl Into<String>) -> Result<Self> {
        let text: String = text.into();
        parse_tree(&text)?;
        Ok(Self { text })
    }

    /// A whole new file. JetBrains gives the XML declaration to `project` and `module` files only,
    /// and ends no file with a line break.
    pub fn create(root: &NewElement) -> Result<Self> {
        let rendered = root.render("", "\n");
        if matches!(root.name.as_str(), "project" | "module") {
            Self::parse(format!("{DECLARATION}\n{rendered}"))
        } else {
            Self::parse(rendered)
        }
    }

    pub fn new_project() -> Result<Self> {
        Self::create(&NewElement::new("project").attribute("version", "4"))
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn into_text(self) -> String {
        self.text
    }

    pub fn tree(&self) -> Result<Document<'_>> {
        parse_tree(&self.text)
    }

    pub fn set_attribute(&mut self, element: &ElementPath, name: &str, value: &str) -> Result<()> {
        let replacement = {
            let tree = self.tree()?;
            let node = resolve(&tree, element)?;
            if node.attribute(name) == Some(value) {
                return Ok(());
            }
            let tag = start_tag(&self.text, node.range().start)?;
            match tag.attribute(&self.text, name) {
                Some((_, attribute)) => Replacement {
                    range: attribute.value.clone(),
                    text: escape_attribute(value, attribute.quote),
                },
                None => {
                    let position = if name == "name" {
                        tag.name_end
                    } else {
                        tag.last_end()
                    };
                    Replacement {
                        range: position..position,
                        text: format!(" {name}=\"{}\"", escape_attribute(value, '"')),
                    }
                }
            }
        };
        self.apply(vec![replacement])
    }

    pub fn remove_attribute(&mut self, element: &ElementPath, name: &str) -> Result<()> {
        let replacement = {
            let tree = self.tree()?;
            let node = resolve(&tree, element)?;
            let tag = start_tag(&self.text, node.range().start)?;
            let Some((index, attribute)) = tag.attribute(&self.text, name) else {
                return Ok(());
            };
            let previous_end = index
                .checked_sub(1)
                .and_then(|index| tag.attributes.get(index))
                .map_or(tag.name_end, SourceAttribute::end);
            Replacement {
                range: previous_end..attribute.end(),
                text: String::new(),
            }
        };
        self.apply(vec![replacement])
    }

    pub fn add_element(&mut self, parent: &ElementPath, child: &NewElement) -> Result<ElementPath> {
        self.insert_element(parent, usize::MAX, child)
    }

    /// Inserts before the element child at `index`, or after the last child when there are not that
    /// many element children.
    pub fn insert_element(
        &mut self,
        parent: &ElementPath,
        index: usize,
        child: &NewElement,
    ) -> Result<ElementPath> {
        let (replacement, index) = {
            let tree = self.tree()?;
            let node = resolve(&tree, parent)?;
            ensure!(
                !node
                    .children()
                    .any(|child| child.is_text() && !is_blank(child.text().unwrap_or(""))),
                "cannot add an element to “{}”, which holds text",
                node.tag_name().name()
            );
            let count = element_children(node).count();
            let replacement = match element_children(node).nth(index) {
                Some(sibling) => self.insertion_before(sibling, child),
                None => self.insertion_at_end(node, child)?,
            };
            (replacement, index.min(count))
        };
        self.apply(vec![replacement])?;
        Ok(parent.child(index))
    }

    /// Drops the comments and unknown children of the old element, so it is only for elements that
    /// Feather wrote itself. In JetBrains' elements, set an attribute or add or remove one child.
    pub fn replace_element(&mut self, element: &ElementPath, new: &NewElement) -> Result<()> {
        let replacement = {
            let tree = self.tree()?;
            let node = resolve(&tree, element)?;
            if new.matches(node) {
                return Ok(());
            }
            let range = node.range();
            let text = new.render(
                line_indent(&self.text, range.start),
                line_ending_near(&self.text, range.start),
            );
            Replacement { range, text }
        };
        self.apply(vec![replacement])
    }

    pub fn remove_element(&mut self, element: &ElementPath) -> Result<()> {
        self.remove_elements(std::slice::from_ref(element))
    }

    /// Removes elements that do not contain one another, all found in the same text so that no
    /// removal moves the path of the next one.
    pub fn remove_elements(&mut self, elements: &[ElementPath]) -> Result<()> {
        let replacements = {
            let tree = self.tree()?;
            elements
                .iter()
                .map(|element| {
                    ensure!(!element.0.is_empty(), "cannot remove the root element");
                    let node = resolve(&tree, element)?;
                    Ok(Replacement {
                        range: removal_range(&self.text, node.range()),
                        text: String::new(),
                    })
                })
                .collect::<Result<Vec<_>>>()?
        };
        self.apply(replacements)
    }

    /// Adds a copy of another file's element with everything in it, also what Feather does not know.
    pub fn copy_element(
        &mut self,
        parent: &ElementPath,
        source: &IdeaDocument,
        element: &ElementPath,
    ) -> Result<ElementPath> {
        let (copied, source_indent) = {
            let tree = source.tree()?;
            let range = resolve(&tree, element)?.range();
            (
                slice(&source.text, range.clone())?.to_string(),
                line_indent(&source.text, range.start).to_string(),
            )
        };
        let mut document = self.clone();
        let path = document.add_element(parent, &NewElement::new("placeholder"))?;
        let replacement = {
            let tree = document.tree()?;
            let range = resolve(&tree, &path)?.range();
            let text = reindent(
                &copied,
                &source_indent,
                line_indent(&document.text, range.start),
                line_ending_near(&document.text, range.start),
            );
            Replacement { range, text }
        };
        document.apply(vec![replacement])?;
        *self = document;
        Ok(path)
    }

    /// An element that already holds text keeps its form, escaped or CDATA; `form_if_empty` decides
    /// for one that does not.
    pub fn set_text(
        &mut self,
        element: &ElementPath,
        text: &str,
        form_if_empty: TextForm,
    ) -> Result<()> {
        let text = normalize_line_endings(text);
        let replacement = {
            let tree = self.tree()?;
            let node = resolve(&tree, element)?;
            let name = node.tag_name().name();
            ensure!(
                element_children(node).next().is_none(),
                "cannot set the text of “{name}”, which holds elements"
            );
            if element_text(node) == text {
                return Ok(());
            }
            let range = node.range();
            let line_ending = line_ending_near(&self.text, range.start);
            let tag = start_tag(&self.text, range.start)?;
            if tag.self_closing {
                let qualified_name = slice(&self.text, range.start + 1..tag.name_end)?;
                Replacement {
                    range: tag.last_end()..range.end,
                    text: format!(
                        ">{}</{qualified_name}>",
                        encode_text(&text, form_if_empty, line_ending)
                    ),
                }
            } else {
                ensure!(
                    !node
                        .children()
                        .any(|child| child.is_comment() || child.is_pi()),
                    "cannot set the text of “{name}” without losing the comment inside it"
                );
                let inner = tag.end..end_tag_start(&self.text, &range)?;
                let current = slice(&self.text, inner.clone())?.trim();
                let form = if current.starts_with(CHARACTER_DATA_START) {
                    TextForm::CharacterData
                } else if current.is_empty() {
                    form_if_empty
                } else {
                    TextForm::Escaped
                };
                Replacement {
                    range: inner,
                    text: encode_text(&text, form, line_ending),
                }
            }
        };
        self.apply(vec![replacement])
    }

    /// Where a position of an element's text, without the white space around that text, is in the
    /// file. For a caller that shows the user the text it has just written.
    pub fn text_position(&self, element: &ElementPath, offset: usize) -> Result<usize> {
        let tree = self.tree()?;
        let node = resolve(&tree, element)?;
        let range = node.range();
        let tag = start_tag(&self.text, range.start)?;
        if tag.self_closing {
            return Ok(range.start);
        }
        let inner = slice(&self.text, tag.end..end_tag_start(&self.text, &range)?)?;
        let start = inner.trim_start();
        let (form, content) = match start.strip_prefix(CHARACTER_DATA_START) {
            Some(content) => (TextForm::CharacterData, content.trim_start()),
            None => (TextForm::Escaped, start),
        };
        let text = element_text(node);
        let before = text.trim_start().get(..offset).unwrap_or("");
        let encoded_length =
            encode_text(before, form, line_ending_near(&self.text, range.start)).len();
        let length = match form {
            TextForm::Escaped => encoded_length,
            TextForm::CharacterData => {
                encoded_length - CHARACTER_DATA_START.len() - CHARACTER_DATA_END.len()
            }
        };
        Ok(tag.end + inner.len() - content.len() + length.min(content.len()))
    }

    /// The component to edit. Refuses two of the same name, as no one can tell which one JetBrains
    /// reads.
    pub fn component(&self, name: &str) -> Result<Option<ElementPath>> {
        let tree = self.tree()?;
        let root = tree.root_element();
        ensure_single_component(root, name)?;
        Ok(find_component(root, name).map(ElementPath::of))
    }

    pub fn find_or_create_component(&mut self, name: &str) -> Result<ElementPath> {
        if let Some(path) = self.component(name)? {
            return Ok(path);
        }
        // JetBrains keeps components sorted by name.
        let index = {
            let tree = self.tree()?;
            element_children(tree.root_element())
                .position(|child| component_name(child).is_some_and(|other| other > name))
                .unwrap_or(usize::MAX)
        };
        self.insert_element(
            &ElementPath::root(),
            index,
            &NewElement::new("component").attribute("name", name),
        )
    }

    fn insertion_before(&self, sibling: Node, child: &NewElement) -> Replacement {
        // A comment on its own line above an element describes it, so it stays with that element.
        let anchor = sibling
            .prev_siblings()
            .skip(1)
            .filter(|node| !(node.is_text() && is_blank(node.text().unwrap_or(""))))
            .take_while(|node| node.is_comment() && starts_its_line(&self.text, node.range().start))
            .last()
            .unwrap_or(sibling);
        let start = anchor.range().start;
        let line_ending = line_ending_near(&self.text, start);
        let indent = line_indent(&self.text, start);
        if starts_its_line(&self.text, start) {
            let position = line_start(&self.text, start);
            Replacement {
                range: position..position,
                text: format!("{indent}{}{line_ending}", child.render(indent, line_ending)),
            }
        } else {
            Replacement {
                range: start..start,
                text: child.render(indent, line_ending),
            }
        }
    }

    fn insertion_at_end(&self, parent: Node, child: &NewElement) -> Result<Replacement> {
        let range = parent.range();
        let tag = start_tag(&self.text, range.start)?;
        let line_ending = line_ending_near(&self.text, range.start);
        let parent_indent = line_indent(&self.text, range.start);
        let child_indent = element_children(parent)
            .filter(|sibling| starts_its_line(&self.text, sibling.range().start))
            .last()
            .map_or_else(
                || format!("{parent_indent}{INDENT}"),
                |sibling| line_indent(&self.text, sibling.range().start).to_string(),
            );
        let on_new_line = format!(
            "{line_ending}{child_indent}{}",
            child.render(&child_indent, line_ending)
        );

        if tag.self_closing {
            let qualified_name = slice(&self.text, range.start + 1..tag.name_end)?;
            return Ok(Replacement {
                range: tag.last_end()..range.end,
                text: format!(">{on_new_line}{line_ending}{parent_indent}</{qualified_name}>"),
            });
        }

        let inner = tag.end..end_tag_start(&self.text, &range)?;
        let last = parent
            .children()
            .rfind(|node| !node.is_text())
            .map(|node| node.range().end);
        Ok(match last {
            Some(end) => Replacement {
                range: end..end,
                text: if slice(&self.text, inner)?.contains('\n') {
                    on_new_line
                } else {
                    child.render(parent_indent, line_ending)
                },
            },
            None => Replacement {
                range: inner,
                text: format!("{on_new_line}{line_ending}{parent_indent}"),
            },
        })
    }

    fn apply(&mut self, mut replacements: Vec<Replacement>) -> Result<()> {
        if replacements.is_empty() {
            return Ok(());
        }
        replacements.sort_by_key(|replacement| (replacement.range.start, replacement.range.end));
        ensure!(
            replacements
                .iter()
                .zip(replacements.iter().skip(1))
                .all(|(first, second)| first.range.end <= second.range.start),
            "two edits overlap"
        );
        let mut text = self.text.clone();
        for replacement in replacements.iter().rev() {
            ensure!(
                text.get(replacement.range.clone()).is_some(),
                "an edit is outside the file"
            );
            text.replace_range(replacement.range.clone(), &replacement.text);
        }
        parse_tree(&text).context("the edited file would not parse")?;
        self.text = text;
        Ok(())
    }
}

impl StartTag {
    fn attribute(&self, text: &str, name: &str) -> Option<(usize, &SourceAttribute)> {
        self.attributes
            .iter()
            .enumerate()
            .find(|(_, attribute)| text.get(attribute.name.clone()) == Some(name))
    }

    fn last_end(&self) -> usize {
        self.attributes
            .last()
            .map_or(self.name_end, SourceAttribute::end)
    }
}

impl SourceAttribute {
    /// The position after the closing quote.
    fn end(&self) -> usize {
        self.value.end + 1
    }
}

/// The first component of this name below the root, for reading.
pub fn find_component<'a, 'input>(root: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    element_children(root).find(|child| component_name(*child) == Some(name))
}

pub fn element_children<'a, 'input>(
    node: Node<'a, 'input>,
) -> impl Iterator<Item = Node<'a, 'input>> {
    node.children().filter(Node::is_element)
}

/// All the text of an element: the parser splits it at comments.
pub fn element_text(node: Node) -> String {
    node.children()
        .filter(Node::is_text)
        .filter_map(|child| child.text())
        .collect()
}

fn component_name<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    if node.has_tag_name("component") {
        node.attribute("name")
    } else {
        None
    }
}

fn ensure_single_component(root: Node, name: &str) -> Result<()> {
    let count = element_children(root)
        .filter(|child| component_name(*child) == Some(name))
        .count();
    ensure!(
        count <= 1,
        "the file has {count} components named “{name}”; remove all but one before changing it"
    );
    Ok(())
}

pub(crate) fn resolve<'a, 'input>(
    tree: &'a Document<'input>,
    path: &ElementPath,
) -> Result<Node<'a, 'input>> {
    let root = tree.root_element();
    let mut node = root;
    for (depth, &index) in path.0.iter().enumerate() {
        node = element_children(node)
            .nth(index)
            .context("there is no element at this path")?;
        if depth == 0
            && let Some(name) = component_name(node)
        {
            ensure_single_component(root, name)?;
        }
    }
    Ok(node)
}

fn parse_tree(text: &str) -> Result<Document<'_>> {
    ensure!(
        !has_conflict_markers(text),
        "the file holds unresolved merge conflict markers"
    );
    Document::parse(text).map_err(|error| match error {
        roxmltree::Error::DtdDetected => anyhow!("the file has a DTD, which Feather does not read"),
        error => anyhow!("the file is not well-formed XML: {error}"),
    })
}

fn has_conflict_markers(text: &str) -> bool {
    let mut lines = text.trim_start_matches(BYTE_ORDER_MARK).lines();
    lines.any(|line| line.starts_with("<<<<<<<")) && lines.any(|line| line.starts_with(">>>>>>>"))
}

fn start_tag(text: &str, start: usize) -> Result<StartTag> {
    let bytes = text.as_bytes();
    let skip_while = |mut position: usize, predicate: fn(u8) -> bool| {
        while bytes.get(position).is_some_and(|&byte| predicate(byte)) {
            position += 1;
        }
        position
    };
    let skip_spaces = |position| skip_while(position, |byte| byte.is_ascii_whitespace());

    let name_end = skip_while(start + 1, |byte| {
        !byte.is_ascii_whitespace() && byte != b'/' && byte != b'>'
    });
    let mut attributes = Vec::new();
    let mut position = name_end;
    loop {
        position = skip_spaces(position);
        match bytes.get(position).context("a start tag does not end")? {
            b'/' | b'>' => break,
            _ => {
                let attribute_end =
                    skip_while(position, |byte| !byte.is_ascii_whitespace() && byte != b'=');
                let name = position..attribute_end;
                let equals = skip_spaces(attribute_end);
                let opening = skip_spaces(equals + 1);
                let quote = match bytes.get(opening) {
                    Some(b'"') => '"',
                    Some(b'\'') => '\'',
                    _ => bail!("an attribute value is not quoted"),
                };
                let value_start = opening + 1;
                let value_length = text
                    .get(value_start..)
                    .and_then(|rest| rest.find(quote))
                    .context("an attribute value does not end")?;
                let value = value_start..value_start + value_length;
                position = value.end + 1;
                attributes.push(SourceAttribute { name, value, quote });
            }
        }
    }
    let self_closing = bytes.get(position) == Some(&b'/');
    let end = position + if self_closing { 2 } else { 1 };
    Ok(StartTag {
        name_end,
        attributes,
        end,
        self_closing,
    })
}

fn end_tag_start(text: &str, element: &Range<usize>) -> Result<usize> {
    let position = slice(text, element.clone())?
        .rfind("</")
        .context("an element has no end tag")?;
    Ok(element.start + position)
}

fn slice(text: &str, range: Range<usize>) -> Result<&str> {
    text.get(range).context("a position is outside the file")
}

fn line_start(text: &str, position: usize) -> usize {
    match text.get(..position).and_then(|before| before.rfind('\n')) {
        Some(newline) => newline + 1,
        None if text.starts_with(BYTE_ORDER_MARK) => BYTE_ORDER_MARK.len_utf8(),
        None => 0,
    }
}

fn starts_its_line(text: &str, position: usize) -> bool {
    text.get(line_start(text, position)..position)
        .is_some_and(is_blank)
}

fn line_indent(text: &str, position: usize) -> &str {
    let line = text.get(line_start(text, position)..).unwrap_or("");
    let length = line
        .find(|character| character != ' ' && character != '\t')
        .unwrap_or(line.len());
    line.get(..length).unwrap_or("")
}

/// Files with mixed line endings exist, so new lines copy the closest existing one.
fn line_ending_near(text: &str, position: usize) -> &'static str {
    let newline = text
        .get(..position)
        .and_then(|before| before.rfind('\n'))
        .or_else(|| {
            text.get(position..)
                .and_then(|after| after.find('\n'))
                .map(|offset| position + offset)
        });
    match newline {
        Some(newline) if text.get(..newline).is_some_and(|line| line.ends_with('\r')) => "\r\n",
        _ => "\n",
    }
}

/// The element with its whole line when nothing else is on that line.
fn removal_range(text: &str, element: Range<usize>) -> Range<usize> {
    let rest = text.get(element.end..).unwrap_or("");
    let after_spaces = rest.trim_start_matches([' ', '\t']);
    let newline_length = if after_spaces.starts_with("\r\n") {
        2
    } else if after_spaces.starts_with('\n') {
        1
    } else {
        0
    };
    if newline_length > 0 && starts_its_line(text, element.start) {
        let spaces_length = rest.len() - after_spaces.len();
        line_start(text, element.start)..element.end + spaces_length + newline_length
    } else {
        element
    }
}

/// The text of an element for a place with another indent. White space can matter inside CDATA and
/// comments, so an element that has either keeps its indent.
fn reindent(text: &str, from: &str, to: &str, line_ending: &str) -> String {
    let text = normalize_line_endings(text);
    if text.contains("<!") {
        return text.replace('\n', line_ending);
    }
    let mut lines = text.split('\n');
    let mut reindented = lines.next().unwrap_or("").to_string();
    for line in lines {
        reindented.push_str(line_ending);
        match line.strip_prefix(from) {
            Some(rest) if rest.trim_start().starts_with('<') => {
                reindented.push_str(to);
                reindented.push_str(rest);
            }
            _ => reindented.push_str(line),
        }
    }
    reindented
}

fn is_blank(text: &str) -> bool {
    text.chars()
        .all(|character| character.is_ascii_whitespace())
}

fn normalize_line_endings(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn escape_attribute(value: &str, quote: char) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '&' => escaped.push_str("&amp;"),
            '"' => escaped.push_str("&quot;"),
            '\'' if quote == '\'' => escaped.push_str("&apos;"),
            '\n' => escaped.push_str("&#10;"),
            '\r' => escaped.push_str("&#13;"),
            '\t' => escaped.push_str("&#9;"),
            character => escaped.push(character),
        }
    }
    escaped
}

/// `text` uses `\n` line breaks, which are written as the file's own line ending.
fn encode_text(text: &str, form: TextForm, line_ending: &str) -> String {
    match form {
        TextForm::Escaped => text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\r', "&#13;")
            .replace('\n', line_ending),
        TextForm::CharacterData => {
            // `]]>` would end the section, so it is split across two sections.
            let content = text
                .replace(CHARACTER_DATA_END, "]]]]><![CDATA[>")
                .replace('\n', line_ending);
            format!("{CHARACTER_DATA_START}{content}{CHARACTER_DATA_END}")
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::IdeaDocument;
    use anyhow::Result;

    /// Proves that an edit changes the named places of a file and no other byte. It runs the edit on
    /// the sample with LF and CRLF, with and without a byte order mark, a final line break and (when
    /// the sample has one) the XML declaration. Each change is a text that occurs once, and what it
    /// becomes; no changes means identical bytes. The sample uses LF and must not rely on a final
    /// line break.
    #[track_caller]
    pub(crate) fn assert_edit(
        sample: &str,
        changes: &[(&str, &str)],
        edit: impl Fn(&mut IdeaDocument) -> Result<()>,
    ) {
        let sample = sample.trim_end_matches('\n');
        let mut samples = vec![sample];
        if sample.starts_with("<?xml")
            && let Some((_, body)) = sample.split_once('\n')
        {
            samples.push(body);
        }
        for sample in samples {
            for line_ending in ["\n", "\r\n"] {
                for byte_order_mark in ["", "\u{feff}"] {
                    for final_line_break in ["", line_ending] {
                        let original = format!(
                            "{byte_order_mark}{}{final_line_break}",
                            sample.replace('\n', line_ending)
                        );
                        let mut expected = original.clone();
                        for (before, after) in changes {
                            let before = before.replace('\n', line_ending);
                            assert_eq!(
                                expected.matches(&before).count(),
                                1,
                                "{before:?} must occur once in {expected:?}"
                            );
                            expected =
                                expected.replacen(&before, &after.replace('\n', line_ending), 1);
                        }
                        let mut document = match IdeaDocument::parse(original.clone()) {
                            Ok(document) => document,
                            Err(error) => panic!("{error:#} in {original:?}"),
                        };
                        if let Err(error) = edit(&mut document) {
                            panic!("{error:#} in {original:?}");
                        }
                        assert_eq!(document.text(), expected, "from {original:?}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::assert_edit;
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- kept -->
<project version="4">
  <?kept instruction?>
  <component name="Alpha" enabled='yes'>
    <!-- about one -->
    <option name="one" value="1" />
    <option name="two" value="2" />
  </component>
  <component name="Gamma"><![CDATA[a < b]]></component>
  <unknown   spaced = "x"	></unknown>
</project>"#;

    fn path(document: &IdeaDocument, indices: &[usize]) -> Result<ElementPath> {
        let path = ElementPath(indices.to_vec());
        resolve(&document.tree()?, &path)?;
        Ok(path)
    }

    fn attribute_of(document: &IdeaDocument, indices: &[usize], name: &str) -> Result<String> {
        let tree = document.tree()?;
        let node = resolve(&tree, &ElementPath(indices.to_vec()))?;
        Ok(node
            .attribute(name)
            .context("the attribute is missing")?
            .to_string())
    }

    #[test]
    fn a_copied_element_keeps_everything_in_it() {
        let source = IdeaDocument::parse(
            "<component name=\"X\">\r\n  <a b='1'>\r\n    <c   d = \"&quot;\" />\r\n  </a>\r\n</component>",
        );
        let source = source.unwrap();
        assert_edit(
            SAMPLE,
            &[(
                "    <option name=\"two\" value=\"2\" />\n",
                "    <option name=\"two\" value=\"2\" />\n    <a b='1'>\n      \
                 <c   d = \"&quot;\" />\n    </a>\n",
            )],
            |document| {
                let copied = document.copy_element(
                    &path(document, &[0])?,
                    &source,
                    &ElementPath(vec![0]),
                )?;
                assert_eq!(copied, ElementPath(vec![0, 2]));
                Ok(())
            },
        );
    }

    #[test]
    fn edits_that_change_nothing_give_identical_bytes() {
        assert_edit(SAMPLE, &[], |document| {
            let alpha = document.find_or_create_component("Alpha")?;
            document.set_attribute(&alpha, "enabled", "yes")?;
            document.remove_attribute(&alpha, "missing")?;
            document.set_text(&path(document, &[1])?, "a < b", TextForm::Escaped)?;
            document.set_text(&path(document, &[2])?, "", TextForm::Escaped)?;
            document.replace_element(
                &path(document, &[0, 0])?,
                &NewElement::new("option")
                    .attribute("value", "1")
                    .attribute("name", "one"),
            )?;
            document.remove_elements(&[])
        });
    }

    #[test]
    fn attributes_keep_their_quotes_and_place() {
        assert_edit(SAMPLE, &[("enabled='yes'", "enabled='no'")], |document| {
            document.set_attribute(&path(document, &[0])?, "enabled", "no")
        });
        assert_edit(
            SAMPLE,
            &[("spaced = \"x\"", "spaced = \"y\" added=\"z\"")],
            |document| {
                let unknown = path(document, &[2])?;
                document.set_attribute(&unknown, "spaced", "y")?;
                document.set_attribute(&unknown, "added", "z")
            },
        );
        assert_edit(
            SAMPLE,
            &[("<unknown   spaced", "<unknown name=\"n\"   spaced")],
            |document| document.set_attribute(&path(document, &[2])?, "name", "n"),
        );
        assert_edit(
            SAMPLE,
            &[("<option name=\"one\" value=\"1\"", "<option value=\"1\"")],
            |document| document.remove_attribute(&path(document, &[0, 0])?, "name"),
        );
        assert_edit(SAMPLE, &[(" enabled='yes'", "")], |document| {
            document.remove_attribute(&path(document, &[0])?, "enabled")
        });
    }

    #[test]
    fn special_characters_are_escaped_and_read_back() -> Result<()> {
        let value = "& < > \" ' \n \r \t é 漢 🦀";
        assert_edit(
            SAMPLE,
            &[(
                "value=\"1\"",
                "value=\"&amp; &lt; &gt; &quot; ' &#10; &#13; &#9; é 漢 🦀\"",
            )],
            |document| document.set_attribute(&path(document, &[0, 0])?, "value", value),
        );
        assert_edit(
            SAMPLE,
            &[(
                "enabled='yes'",
                "enabled='&amp; &lt; &gt; &quot; &apos; &#10; &#13; &#9; é 漢 🦀'",
            )],
            |document| document.set_attribute(&path(document, &[0])?, "enabled", value),
        );

        let mut document = IdeaDocument::parse(SAMPLE)?;
        document.set_attribute(&path(&document, &[0, 0])?, "value", value)?;
        assert_eq!(attribute_of(&document, &[0, 0], "value")?, value);
        Ok(())
    }

    #[test]
    fn elements_are_added_after_the_last_child() {
        assert_edit(
            SAMPLE,
            &[(
                "value=\"2\" />",
                "value=\"2\" />\n    <list>\n      <item value=\"a\" />\n    </list>",
            )],
            |document| {
                let added = document.add_element(
                    &path(document, &[0])?,
                    &NewElement::new("list").child(NewElement::new("item").attribute("value", "a")),
                )?;
                assert_eq!(added, path(document, &[0, 2])?);
                Ok(())
            },
        );
    }

    #[test]
    fn elements_are_added_before_a_sibling_and_its_comment() {
        assert_edit(
            SAMPLE,
            &[(
                "    <!-- about one -->",
                "    <option name=\"zero\" />\n    <!-- about one -->",
            )],
            |document| {
                document.insert_element(
                    &path(document, &[0])?,
                    0,
                    &NewElement::new("option").attribute("name", "zero"),
                )?;
                Ok(())
            },
        );
    }

    #[test]
    fn elements_are_added_into_empty_elements() {
        for empty in ["<a />", "<a/>", "<a></a>", "<a>\n  </a>"] {
            let sample = format!("<project>\n  {empty}\n</project>");
            assert_edit(&sample, &[(empty, "<a>\n    <b />\n  </a>")], |document| {
                document.add_element(&path(document, &[0])?, &NewElement::new("b"))?;
                Ok(())
            });
        }
        assert_edit(
            "<!-- kept -->\n<project version=\"4\" />",
            &[(" />", ">\n  <b />\n</project>")],
            |document| {
                document.add_element(&ElementPath::root(), &NewElement::new("b"))?;
                Ok(())
            },
        );
    }

    #[test]
    fn elements_on_one_line_stay_on_one_line() {
        assert_edit("<a><b /></a>", &[("<b />", "<b /><c />")], |document| {
            document.add_element(&ElementPath::root(), &NewElement::new("c"))?;
            Ok(())
        });
        assert_edit("<a><b /><c /></a>", &[("<b />", "")], |document| {
            document.remove_element(&path(document, &[0])?)
        });
    }

    #[test]
    fn elements_are_removed_with_their_line() {
        assert_edit(
            SAMPLE,
            &[("    <option name=\"one\" value=\"1\" />\n", "")],
            |document| document.remove_element(&path(document, &[0, 0])?),
        );
        assert_edit(
            SAMPLE,
            &[
                ("    <option name=\"one\" value=\"1\" />\n", ""),
                ("    <option name=\"two\" value=\"2\" />\n", ""),
            ],
            |document| {
                document.remove_elements(&[path(document, &[0, 0])?, path(document, &[0, 1])?])
            },
        );
    }

    #[test]
    fn elements_are_replaced_in_place() {
        assert_edit(
            SAMPLE,
            &[(
                "<option name=\"two\" value=\"2\" />",
                "<set>\n      <item />\n    </set>",
            )],
            |document| {
                document.replace_element(
                    &path(document, &[0, 1])?,
                    &NewElement::new("set").child(NewElement::new("item")),
                )
            },
        );
    }

    #[test]
    fn text_keeps_its_form() {
        assert_edit(
            SAMPLE,
            &[(
                "<![CDATA[a < b]]>",
                "<![CDATA[x ]]]]><![CDATA[> \"y\"\nz]]>",
            )],
            |document| {
                let gamma = path(document, &[1])?;
                document.set_text(&gamma, "x ]]> \"y\"\r\nz", TextForm::Escaped)?;
                let tree = document.tree()?;
                assert_eq!(element_text(resolve(&tree, &gamma)?), "x ]]> \"y\"\nz");
                Ok(())
            },
        );
        assert_edit(
            "<a>\n  <b>old</b>\n</a>",
            &[("old", "&lt;&amp;&gt; &quot;'\n\té")],
            |document| {
                document.set_text(
                    &path(document, &[0])?,
                    "<&> \"'\n\té",
                    TextForm::CharacterData,
                )
            },
        );
        for empty in ["<b />", "<b/>", "<b></b>"] {
            let sample = format!("<a>\n  {empty}\n</a>");
            assert_edit(&sample, &[(empty, "<b><![CDATA[{}]]></b>")], |document| {
                document.set_text(&path(document, &[0])?, "{}", TextForm::CharacterData)
            });
        }
        assert_edit("<a><b>old</b></a>", &[("old", "")], |document| {
            document.set_text(&path(document, &[0])?, "", TextForm::Escaped)
        });
    }

    #[test]
    fn text_is_not_set_over_elements_or_comments() -> Result<()> {
        let mut document = IdeaDocument::parse("<a><b><c /></b><d>x<!-- y --></d></a>")?;
        for index in [0, 1] {
            let element = path(&document, &[index])?;
            assert!(document.set_text(&element, "z", TextForm::Escaped).is_err());
        }
        assert_eq!(document.text(), "<a><b><c /></b><d>x<!-- y --></d></a>");
        Ok(())
    }

    #[test]
    fn a_missing_component_is_inserted_in_sorted_place() {
        assert_edit(
            SAMPLE,
            &[(
                "  <component name=\"Alpha\"",
                "  <component name=\"Aardvark\" />\n  <component name=\"Alpha\"",
            )],
            |document| {
                document.find_or_create_component("Aardvark")?;
                Ok(())
            },
        );
        assert_edit(
            SAMPLE,
            &[(
                "  <component name=\"Gamma\"",
                "  <component name=\"Beta\" />\n  <component name=\"Gamma\"",
            )],
            |document| {
                document.find_or_create_component("Beta")?;
                Ok(())
            },
        );
        assert_edit(
            SAMPLE,
            &[("></unknown>", "></unknown>\n  <component name=\"Zeta\" />")],
            |document| {
                document.find_or_create_component("Zeta")?;
                Ok(())
            },
        );
    }

    #[test]
    fn new_files_follow_jetbrains_style() -> Result<()> {
        let mut project = IdeaDocument::new_project()?;
        assert_eq!(
            project.text(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<project version=\"4\" />"
        );
        let component = project.find_or_create_component("X")?;
        project.add_element(
            &component,
            &NewElement::new("option")
                .attribute("value", "true")
                .attribute("name", "FLAG"),
        )?;
        assert_eq!(
            project.into_text(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<project version=\"4\">\n  \
             <component name=\"X\">\n    <option name=\"FLAG\" value=\"true\" />\n  \
             </component>\n</project>"
        );

        let module = IdeaDocument::create(&NewElement::new("module").attribute("version", "4"))?;
        assert!(module.text().starts_with(DECLARATION));
        let scheme = IdeaDocument::create(&NewElement::new("component").attribute("name", "X"))?;
        assert_eq!(scheme.text(), "<component name=\"X\" />");

        let holder = IdeaDocument::create(
            &NewElement::new("a")
                .child(NewElement::new("b").text("x < y", TextForm::Escaped))
                .child(NewElement::new("c").text("x < y", TextForm::CharacterData)),
        )?;
        assert_eq!(
            holder.text(),
            "<a>\n  <b>x &lt; y</b>\n  <c><![CDATA[x < y]]></c>\n</a>"
        );
        Ok(())
    }

    #[test]
    fn mixed_line_endings_stay_as_they_are() -> Result<()> {
        let original = "<a>\r\n  <b />\n  <c />\r\n</a>\n";
        let mut document = IdeaDocument::parse(original)?;
        document.add_element(&ElementPath::root(), &NewElement::new("d"))?;
        assert_eq!(
            document.text(),
            "<a>\r\n  <b />\n  <c />\r\n  <d />\r\n</a>\n"
        );
        document.insert_element(&ElementPath::root(), 1, &NewElement::new("e"))?;
        assert_eq!(
            document.text(),
            "<a>\r\n  <b />\n  <e />\n  <c />\r\n  <d />\r\n</a>\n"
        );
        document.remove_element(&path(&document, &[0])?)?;
        assert_eq!(
            document.text(),
            "<a>\r\n  <e />\n  <c />\r\n  <d />\r\n</a>\n"
        );
        Ok(())
    }

    #[test]
    fn tab_indentation_is_copied() {
        assert_edit(
            "<a>\n\t<b />\n</a>",
            &[("<b />", "<b />\n\t<c />")],
            |document| {
                document.add_element(&ElementPath::root(), &NewElement::new("c"))?;
                Ok(())
            },
        );
    }

    #[test]
    fn broken_files_are_refused() {
        for (text, reason) in [
            ("<a><b></a>", "not well-formed"),
            ("", "not well-formed"),
            ("<!DOCTYPE a [<!ENTITY b \"c\">]>\n<a>&b;</a>", "DTD"),
            (
                "<a>\n<<<<<<< HEAD\n<b />\n=======\n<c />\n>>>>>>> other\n</a>",
                "conflict",
            ),
            (
                "<a><!--\n<<<<<<< HEAD\n=======\n>>>>>>> other\n--></a>",
                "conflict",
            ),
        ] {
            match IdeaDocument::parse(text) {
                Ok(_) => panic!("{text:?} was accepted"),
                Err(error) => assert!(error.to_string().contains(reason), "{error} for {text:?}"),
            }
        }
    }

    #[test]
    fn a_duplicated_component_is_not_edited() -> Result<()> {
        let original = "<project>\n  <component name=\"A\"><b /></component>\n  \
                        <component name=\"A\" />\n  <component name=\"C\" />\n</project>";
        let mut document = IdeaDocument::parse(original)?;
        assert!(document.component("A").is_err());
        assert!(document.find_or_create_component("A").is_err());
        assert!(
            document
                .set_attribute(&ElementPath(vec![0, 0]), "x", "y")
                .is_err()
        );
        assert!(document.remove_element(&ElementPath(vec![1])).is_err());
        assert_eq!(document.text(), original);

        let other = document.find_or_create_component("C")?;
        document.set_attribute(&other, "x", "y")?;
        assert!(document.text().contains("<component name=\"C\" x=\"y\" />"));
        Ok(())
    }

    #[test]
    fn a_refused_edit_leaves_the_text() -> Result<()> {
        let mut document = IdeaDocument::parse("<a />")?;
        assert!(
            document
                .set_attribute(&ElementPath::root(), "x", "\u{1}")
                .is_err()
        );
        assert!(document.remove_element(&ElementPath::root()).is_err());
        assert_eq!(document.text(), "<a />");
        Ok(())
    }
}
