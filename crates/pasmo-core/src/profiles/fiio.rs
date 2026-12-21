use std::{collections::BTreeMap, ops::Range};

use anyhow::{Context, Result, bail, ensure};
use quick_xml::{
    NsReader,
    events::{BytesStart, Event},
    name::ResolveResult,
};

use super::{ImportError, ImportedProfile, MAX_FILE, kind};
use crate::{Band, Profile, Shape};

#[derive(Debug)]
pub struct ControlDocument {
    bytes: Box<str>,
    original: Profile,
    preamp: Option<Range<usize>>,
    bands: Vec<[Option<Range<usize>>; 4]>,
    model: String,
    name: String,
    description: String,
    name_span: Option<Range<usize>>,
    name_empty_tag: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ControlExportError {
    #[error("the indexed band layout no longer matches the source")]
    Layout,
    #[error("an edited value has markup that cannot be replaced without losing source data")]
    AmbiguousField,
    #[error("the XML name exceeds 256 UTF-8 bytes")]
    NameTooLong,
    #[error("the XML name contains a character not allowed in XML")]
    InvalidName,
    #[error("the edited XML exceeds the 1 MiB limit")]
    TooLarge,
}

impl ControlDocument {
    pub fn model(&self) -> &str {
        &self.model
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn description(&self) -> &str {
        &self.description
    }

    /// The caller must pass the applied curve owned by this document, not a curve
    /// selected by value equality. `name` is only for an explicit XML rename.
    pub fn export(
        &self,
        profile: &Profile,
        name: Option<&str>,
    ) -> Result<Vec<u8>, ControlExportError> {
        use ControlExportError::*;
        if profile.bands.len() != self.bands.len() {
            return Err(Layout);
        }
        let mut edits = Vec::new();
        let mut replace = |span: &Option<Range<usize>>, value: String| {
            edits.push((span.clone().ok_or(AmbiguousField)?, value));
            Ok(())
        };
        if profile.preamp != self.original.preamp {
            replace(
                &self.preamp,
                format!("{:.1}", f64::from(profile.preamp) / 10.),
            )?;
        }
        for ((new, old), positions) in profile
            .bands
            .iter()
            .zip(&self.original.bands)
            .zip(&self.bands)
        {
            if new.hz == 0 || new.q == 0 {
                return Err(Layout);
            }
            if new.shape != old.shape {
                let code = if positions[0].as_ref().is_some_and(|span| {
                    self.bytes.as_bytes()[span.clone()]
                        .iter()
                        .all(u8::is_ascii_digit)
                }) {
                    kind(new.shape).to_string()
                } else {
                    super::code(new.shape).to_owned()
                };
                replace(&positions[0], code)?;
            }
            if new.hz != old.hz {
                replace(&positions[1], new.hz.to_string())?;
            }
            if new.gain != old.gain {
                replace(&positions[2], format!("{:.1}", f64::from(new.gain) / 10.))?;
            }
            if new.q != old.q {
                replace(&positions[3], format!("{:.2}", f64::from(new.q) / 100.))?;
            }
        }
        if let Some(name) = name {
            if name.len() > 256 {
                return Err(NameTooLong);
            }
            if !valid_xml_text(name) {
                return Err(InvalidName);
            }
            if name != self.name {
                let escaped = quick_xml::escape::escape(name).replace('\r', "&#13;");
                replace(
                    &self.name_span,
                    if self.name_empty_tag {
                        format!(">{escaped}</styleName>")
                    } else {
                        escaped
                    },
                )?;
            }
        }
        // Offsets are in file order, not band index order, and include the BOM.
        edits.sort_unstable_by_key(|(span, _)| span.start);
        let mut output = Vec::with_capacity(self.bytes.len());
        let mut start = 0;
        for (span, value) in edits {
            output.extend_from_slice(&self.bytes.as_bytes()[start..span.start]);
            output.extend_from_slice(value.as_bytes());
            start = span.end;
        }
        output.extend_from_slice(&self.bytes.as_bytes()[start..]);
        if output.len() > MAX_FILE {
            return Err(TooLarge);
        }
        Ok(output)
    }
}

/// Parses a signed decimal exactly on the given base-ten grid (decimal places).
/// Floating-point comparisons cannot distinguish an off-grid digit after enough zeros.
pub fn exact_decimal(input: &str, places: usize) -> Option<i64> {
    if places > 18 {
        return None;
    }
    let input = input.trim_matches(xml_space);
    let (negative, digits) = if let Some(digits) = input.strip_prefix('-') {
        (true, digits)
    } else {
        (false, input.strip_prefix('+').unwrap_or(input))
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if (whole.is_empty() && fraction.is_empty()) || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let fraction = fraction.trim_end_matches('0');
    if fraction.len() > places {
        return None;
    }
    let mut value = 0i64;
    for b in whole
        .bytes()
        .chain(fraction.bytes())
        .chain(std::iter::repeat_n(b'0', places - fraction.len()))
    {
        if !b.is_ascii_digit() {
            return None;
        }
        let digit = i64::from(b - b'0');
        value = value
            .checked_mul(10)?
            .checked_add(if negative { -digit } else { digit })?;
    }
    Some(value)
}

fn xml_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}
pub fn valid_xml_text(text: &str) -> bool {
    text.chars().all(xml_char)
}

fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

fn name_start(c: char) -> bool {
    matches!(c, 'a'..='z' | 'A'..='Z' | '_' | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}'
        | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}'
        | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}'
        | '\u{3001}'..='\u{D7FF}' | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}
fn xml_name(name: &str) -> bool {
    fn part(s: &str) -> bool {
        let mut chars = s.chars();
        chars.next().is_some_and(name_start)
            && chars.all(|c| {
                name_start(c)
                    || matches!(c,
            '0'..='9' | '-' | '.' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
            })
    }
    name.split_once(':')
        .map_or_else(|| part(name), |(prefix, local)| part(prefix) && part(local))
}

struct Element {
    tag: String,
    attributes: BTreeMap<String, String>,
    children: Vec<Self>,
    text: String,
    span: Range<usize>,
    empty: bool,
    comment: bool,
}

impl Element {
    fn attr(&self, key: &str) -> &str {
        self.attributes.get(key).map_or("", String::as_str)
    }

    fn fields(&self, children: &[&str], params: &[&str]) -> Result<Vec<&Self>> {
        ensure!(
            self.text.chars().all(xml_space),
            "unexpected container text"
        );
        ensure!(
            self.children.len() == children.len() + params.len(),
            "unexpected or missing elements"
        );
        let mut fields = Vec::with_capacity(self.children.len());
        for child in children {
            fields.push(
                self.children
                    .iter()
                    .find(|e| e.tag == *child)
                    .context("missing element")?,
            );
        }
        for param in params {
            fields.push(
                self.children
                    .iter()
                    .find(|e| e.tag == "param" && e.attr("name") == *param)
                    .context("missing parameter")?,
            );
        }
        Ok(fields)
    }

    fn scalar(&self) -> Result<&str> {
        ensure!(self.children.is_empty(), "unexpected element inside field");
        Ok(&self.text)
    }

    fn numeric_span(&self, input: &str) -> Option<Range<usize>> {
        let raw = &input[self.span.clone()];
        if raw.contains(['<', '&']) {
            return None;
        }
        let start = raw.len() - raw.trim_start_matches(xml_space).len();
        Some(self.span.start + start..self.span.start + raw.trim_end_matches(xml_space).len())
    }
}

// quick-xml tokenizes the input; the tree retains offsets and checks the XML
// constraints needed before either layout can be interpreted or rewritten.
fn read_tree(input: &str, body: &str) -> Result<Element> {
    ensure!(input.chars().all(xml_char), "character not allowed in XML");
    let offset = input.len() - body.len();
    let mut reader = NsReader::from_str(body);
    reader.config_mut().enable_all_checks(true);
    let mut stack: Vec<Element> = Vec::new();
    let mut root = None;
    loop {
        let start = reader.buffer_position() as usize + offset;
        let event = reader.read_event()?;
        let end = reader.buffer_position() as usize + offset;
        match event {
            Event::Start(ref event_start) | Event::Empty(ref event_start) => {
                ensure!(stack.len() < 16, "XML nesting is too deep");
                let name = event_start.name();
                let name_str = std::str::from_utf8(name.as_ref())?;
                ensure!(xml_name(name_str), "invalid element name");
                let tag = match reader.resolver().resolve_element(name).0 {
                    ResolveResult::Unbound => name_str.to_owned(),
                    ResolveResult::Bound(_) => String::new(),
                    ResolveResult::Unknown(_) => bail!("unbound XML prefix"),
                };
                let attributes = attributes(&reader, event_start)?;
                let empty = matches!(event, Event::Empty(_));
                let element = Element {
                    tag,
                    attributes,
                    children: Vec::new(),
                    text: String::new(),
                    span: if empty { end - 2..end } else { end..end },
                    empty,
                    comment: false,
                };
                if empty {
                    complete(&mut root, &mut stack, element)?;
                } else {
                    stack.push(element);
                }
            }
            Event::End(_) => {
                let mut element = stack.pop().context("orphan closing tag")?;
                element.span.end = start;
                complete(&mut root, &mut stack, element)?;
            }
            Event::Text(text) => {
                let text = text.xml10_content()?;
                ensure!(
                    !text.contains("]]>") && !text.contains('&'),
                    "invalid XML text"
                );
                if let Some(element) = stack.last_mut() {
                    element.text.push_str(&text);
                } else {
                    ensure!(text.chars().all(xml_space), "text outside root");
                }
            }
            Event::CData(text) => stack
                .last_mut()
                .context("CDATA outside root")?
                .text
                .push_str(&text.xml10_content()?),
            Event::GeneralRef(reference) => {
                let decoded = if let Some(c) = reference.resolve_char_ref()? {
                    ensure!(xml_char(c), "character reference not allowed in XML");
                    c
                } else {
                    match reference.as_ref() {
                        b"amp" => '&',
                        b"lt" => '<',
                        b"gt" => '>',
                        b"apos" => '\'',
                        b"quot" => '"',
                        _ => bail!("unsupported XML reference"),
                    }
                };
                stack
                    .last_mut()
                    .context("reference outside root")?
                    .text
                    .push(decoded);
            }
            Event::Decl(decl) => {
                ensure!(
                    start == offset && decl.version()?.as_ref() == b"1.0",
                    "invalid XML declaration"
                );
                let declaration = BytesStart::from_content(std::str::from_utf8(decl.as_ref())?, 3);
                let values = attributes(&reader, &declaration)?;
                ensure!(
                    values
                        .keys()
                        .all(|key| matches!(key.as_str(), "version" | "encoding" | "standalone")),
                    "invalid XML declaration"
                );
                let keys = declaration
                    .attributes()
                    .map(|attribute| attribute.map(|a| a.key.as_ref().to_vec()))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                ensure!(
                    !keys
                        .windows(2)
                        .any(|w| w[0] == b"standalone" && w[1] == b"encoding"),
                    "invalid XML declaration order"
                );
                ensure!(
                    decl.encoding()
                        .transpose()?
                        .is_none_or(|value| value.eq_ignore_ascii_case(b"UTF-8")),
                    "only UTF-8 XML is supported"
                );
                ensure!(
                    decl.standalone()
                        .transpose()?
                        .is_none_or(|value| matches!(value.as_ref(), b"yes" | b"no")),
                    "invalid standalone declaration"
                );
            }
            Event::Comment(_) => {
                if let Some(element) = stack.last_mut() {
                    element.comment = true;
                }
            }
            Event::DocType(_) | Event::PI(_) => bail!("unsupported XML construct"),
            Event::Eof => break,
        }
    }
    ensure!(stack.is_empty(), "unclosed XML element");
    root.context("missing XML root")
}

fn attributes(
    reader: &NsReader<&[u8]>,
    event: &BytesStart<'_>,
) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    let mut expanded = std::collections::BTreeSet::new();
    // The attribute iterator also accepts adjacent quoted attributes. Require
    // XML whitespace between them before interpreting names or decoded values.
    let raw = event.attributes_raw();
    let mut quote = None;
    for (i, &byte) in raw.iter().enumerate() {
        match quote {
            Some(delimiter) if byte == delimiter => {
                ensure!(
                    raw.get(i + 1).is_none_or(u8::is_ascii_whitespace),
                    "missing attribute separator"
                );
                quote = None;
            }
            None if matches!(byte, b'\'' | b'"') => quote = Some(byte),
            _ => {}
        }
    }
    for attr in event.attributes().with_checks(false) {
        let attr = attr?;
        let key = std::str::from_utf8(attr.key.as_ref())?;
        ensure!(xml_name(key), "invalid attribute name");
        if key != "xmlns" && !key.starts_with("xmlns:") {
            let (namespace, local) = reader.resolver().resolve_attribute(attr.key);
            let namespace = match namespace {
                ResolveResult::Unbound => None,
                ResolveResult::Bound(ns) => Some(ns),
                ResolveResult::Unknown(_) => bail!("unbound attribute prefix"),
            };
            ensure!(
                expanded.insert((namespace, local)),
                "duplicate expanded attribute"
            );
        }
        let raw = std::str::from_utf8(&attr.value)?;
        ensure!(!raw.contains('<'), "invalid character in attribute");
        let normalized = raw.replace("\r\n", "\n").replace(['\r', '\n', '\t'], " ");
        let value =
            quick_xml::escape::unescape_with(&normalized, quick_xml::escape::resolve_xml_entity)?
                .into_owned();
        ensure!(
            value.chars().all(xml_char),
            "invalid attribute character reference"
        );
        ensure!(
            values.insert(key.to_owned(), value).is_none(),
            "duplicate attribute"
        );
    }
    Ok(values)
}

fn complete(root: &mut Option<Element>, stack: &mut [Element], element: Element) -> Result<()> {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(element);
    } else {
        ensure!(root.replace(element).is_none(), "multiple XML roots");
    }
    Ok(())
}

const CONTROL_PARAMS: &[&str] = &["type", "freq", "gain", "q"];
const DSP_PARAMS: &[&str] = &["type", "freq", "gain", "q", "s"];

enum Layout {
    Unknown,
    Control,
    Dsp,
}

fn layout(root: &Element) -> Result<Layout> {
    if root.tag != "FiiO_DSP" {
        return Ok(Layout::Unknown);
    }
    let eq = root
        .children
        .iter()
        .find(|e| e.tag == "module" && e.attr("name") == "EQ");
    let extended = root
        .children
        .iter()
        .any(|e| e.tag == "module" && e.attr("name") == "Extended");
    let group = eq.and_then(|eq| eq.children.iter().find(|e| e.tag == "eqGroup"));
    let master = group.is_some_and(|g| {
        g.children
            .iter()
            .any(|e| e.tag == "param" && e.attr("name") == "masterGain")
    });
    let dsp = extended
        || group.is_some_and(|g| {
            g.children.iter().any(|e| {
                (e.tag == "param" && matches!(e.attr("name"), "currEQIndex" | "eqIsPass"))
                    || (e.tag == "eqList"
                        && e.children.iter().filter(|b| b.tag == "eq").any(|b| {
                            b.children
                                .iter()
                                .any(|e| e.tag == "param" && e.attr("name") == "s")
                        }))
            })
        });
    let metadata = root
        .children
        .iter()
        .any(|e| matches!(e.tag.as_str(), "styleName" | "description"));
    match (root.attr("version"), master, metadata, dsp) {
        (_, true, _, true) | ("0.0.1", _, _, true) | ("1.0", true, _, _) => {
            bail!("conflicting FiiO XML layout and version")
        }
        ("0.0.1", _, _, false) if eq.is_some() && (master || metadata || group.is_some()) => {
            Ok(Layout::Control)
        }
        ("1.0", false, false, true) if eq.is_some() => Ok(Layout::Dsp),
        ("1.0", false, true, true) => bail!("conflicting FiiO XML fields"),
        _ => Ok(Layout::Unknown),
    }
}

fn index(band: &Element) -> Result<usize> {
    let index = band.attr("index");
    ensure!(
        band.tag == "eq" && !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()),
        "invalid band index"
    );
    Ok(index.parse()?)
}

fn ordered_bands(list: &Element, limits: Range<usize>) -> Result<Vec<&Element>> {
    ensure!(
        list.text.chars().all(xml_space) && limits.contains(&list.children.len()),
        "invalid band count"
    );
    let mut ordered = vec![None; list.children.len()];
    for band in &list.children {
        let slot = ordered
            .get_mut(index(band)?)
            .context("band index out of range")?;
        ensure!(slot.replace(band).is_none(), "duplicate band index");
    }
    ordered
        .into_iter()
        .map(|b| b.context("missing band index"))
        .collect()
}

fn control_shape(s: &str) -> Result<Shape> {
    if let [digit @ b'0'..=b'6'] = s.as_bytes() {
        return Shape::from_code(digit - b'0').context("unsupported filter type");
    }
    match s {
        "PK" => Ok(Shape::Peak),
        "LSC" | "LS" | "LSQ" => Ok(Shape::LowShelf),
        "HSC" | "HS" | "HSQ" => Ok(Shape::HighShelf),
        "BP" | "BPQ" => Ok(Shape::BandPass),
        "LP" | "LPQ" => Ok(Shape::LowPass),
        "HP" | "HPQ" => Ok(Shape::HighPass),
        "AP" | "APQ" => Ok(Shape::AllPass),
        _ => bail!("unsupported filter type"),
    }
}

fn control(input: &str, root: &Element) -> Result<ImportedProfile> {
    let fields = root.fields(&["module", "styleName", "description"], &[])?;
    let [module, name, description] = fields[..] else {
        unreachable!()
    };
    ensure!(
        module.attr("name") == "EQ" && !root.attr("model").trim().is_empty(),
        "missing model or EQ module"
    );
    let group = module.fields(&["eqGroup"], &[])?[0].fields(&["eqList"], &["masterGain"])?;
    let preamp = number::<i16>(group[1], 1)?;
    let mut bands = Vec::new();
    let mut positions = Vec::new();
    for band in ordered_bands(group[0], 1..129)? {
        let fields = band.fields(&[], CONTROL_PARAMS)?;
        let [kind, hz, gain, q] = fields[..] else {
            unreachable!()
        };
        let hz =
            super::hz(hz.scalar()?.trim_matches(xml_space)).map_err(|_| ImportError::XmlNumber)?;
        let quality = number::<u16>(q, 2)?;
        ensure!(quality > 0, ImportError::XmlNumber);
        bands.push(Band {
            shape: control_shape(kind.scalar()?.trim_matches(xml_space))?,
            hz,
            gain: number(gain, 1)?,
            q: quality,
        });
        positions.push(std::array::from_fn(|i| fields[i].numeric_span(input)));
    }
    let profile = Profile { preamp, bands };
    Ok(ImportedProfile {
        control: Some(ControlDocument {
            bytes: input.into(),
            original: profile.clone(),
            model: root.attr("model").to_owned(),
            name: name.scalar()?.to_owned(),
            description: description.scalar()?.to_owned(),
            preamp: group[1].numeric_span(input),
            bands: positions,
            name_span: (!name.comment).then(|| name.span.clone()),
            name_empty_tag: name.empty,
        }),
        profile,
    })
}

fn number<T: TryFrom<i64>>(field: &Element, places: usize) -> Result<T> {
    exact_decimal(field.scalar()?, places)
        .and_then(|value| T::try_from(value).ok())
        .ok_or_else(|| ImportError::XmlNumber.into())
}

fn dsp(root: &Element) -> Result<()> {
    ensure!(
        root.text.chars().all(xml_space)
            && root.children.len() == 2
            && !root.attr("model").trim().is_empty(),
        "invalid DSP modules or model"
    );
    let module = |name| {
        root.children
            .iter()
            .find(|e| e.tag == "module" && e.attr("name") == name)
            .context("missing DSP module")
    };
    let fields = module("EQ")?.fields(&["eqGroup"], &[])?[0]
        .fields(&["eqList"], &["currEQIndex", "eqIsPass"])?;
    let raw = |field: &Element| -> Result<()> {
        let digits = field.scalar()?.trim_matches(xml_space);
        ensure!(
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
            "invalid raw DSP code"
        );
        Ok(())
    };
    raw(fields[1])?;
    raw(fields[2])?;
    for band in ordered_bands(fields[0], 31..32)? {
        for field in band.fields(&[], DSP_PARAMS)? {
            raw(field)?;
        }
    }
    let extended = module("Extended")?.fields(&["drcdre", "compressor", "limiter"], &["volume"])?;
    raw(extended[3])?;
    for (group, params) in extended.into_iter().zip([
        &["threshold", "attack", "release", "ratio", "depth"][..],
        &["threshold", "attack", "release", "ratio"],
        &["threshold", "attack", "release"],
    ]) {
        for field in group.fields(&[], params)? {
            raw(field)?;
        }
    }
    Ok(())
}

pub(super) fn import(input: &str, body: &str) -> Result<ImportedProfile, ImportError> {
    let root = read_tree(input, body).map_err(ImportError::Xml)?;
    match layout(&root).map_err(ImportError::Xml)? {
        Layout::Unknown => Err(ImportError::UnknownXml),
        Layout::Control => control(input, &root).map_err(|error| {
            error
                .downcast::<ImportError>()
                .unwrap_or_else(ImportError::Xml)
        }),
        Layout::Dsp => {
            dsp(&root).map_err(ImportError::Xml)?;
            Err(ImportError::Dsp)
        }
    }
}

#[cfg(test)]
mod tests;
