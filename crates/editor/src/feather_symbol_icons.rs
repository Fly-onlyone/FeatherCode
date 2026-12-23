//! Feather: the icons of the kinds of symbol in the rows of code completion, drawn for Feather.

use gpui::{Hsla, rgb};
use lsp::CompletionItemKind;
use theme::Appearance;
use ui::{Tooltip, prelude::*};

/// Kinds that read as one group share a colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SymbolColor {
    Callable,
    Member,
    Variable,
    Constant,
    Type,
    Contract,
    Container,
    Word,
}

impl SymbolColor {
    /// One colour per theme appearance, each legible on the backgrounds of that appearance.
    pub(crate) fn color(self, appearance: Appearance) -> Hsla {
        let (on_dark, on_light) = match self {
            Self::Callable => (0xc792ea, 0x7b2fa8),
            Self::Member => (0xf78c6c, 0xa33f0b),
            Self::Variable => (0x89ddff, 0x0b6480),
            Self::Constant => (0xffcb6b, 0x7a5600),
            Self::Type => (0x82aaff, 0x1d56c4),
            Self::Contract => (0xc3e88d, 0x356b14),
            Self::Container => (0xb0bec5, 0x4a626d),
            Self::Word => (0xff9aa8, 0xb3261e),
        };
        rgb(match appearance {
            Appearance::Dark => on_dark,
            Appearance::Light => on_light,
        })
        .into()
    }
}

pub(crate) fn symbol_icon(kind: CompletionItemKind) -> (&'static str, SymbolColor) {
    use SymbolColor::*;

    macro_rules! icon {
        ($name:literal, $color:expr) => {
            (
                concat!("icons/feather_symbol_icons/", $name, ".svg"),
                $color,
            )
        };
    }
    match kind {
        CompletionItemKind::METHOD => icon!("method", Callable),
        CompletionItemKind::FUNCTION => icon!("function", Callable),
        CompletionItemKind::CONSTRUCTOR => icon!("constructor", Callable),
        CompletionItemKind::FIELD => icon!("field", Member),
        CompletionItemKind::PROPERTY => icon!("property", Member),
        CompletionItemKind::EVENT => icon!("property", Member),
        CompletionItemKind::VARIABLE => icon!("variable", Variable),
        CompletionItemKind::REFERENCE => icon!("variable", Variable),
        CompletionItemKind::CONSTANT => icon!("constant", Constant),
        CompletionItemKind::VALUE => icon!("constant", Constant),
        CompletionItemKind::UNIT => icon!("constant", Constant),
        CompletionItemKind::ENUM_MEMBER => icon!("enum_member", Constant),
        CompletionItemKind::CLASS => icon!("class", Type),
        CompletionItemKind::STRUCT => icon!("struct", Type),
        CompletionItemKind::TYPE_PARAMETER => icon!("type_parameter", Type),
        CompletionItemKind::INTERFACE => icon!("interface", Contract),
        CompletionItemKind::ENUM => icon!("enum", Contract),
        CompletionItemKind::MODULE => icon!("module", Container),
        CompletionItemKind::FILE => icon!("file", Container),
        CompletionItemKind::FOLDER => icon!("folder", Container),
        CompletionItemKind::KEYWORD => icon!("keyword", Word),
        CompletionItemKind::OPERATOR => icon!("keyword", Word),
        CompletionItemKind::SNIPPET => icon!("snippet", Word),
        CompletionItemKind::TEXT => icon!("text", Container),
        _ => icon!("other", Container),
    }
}

/// The slot keeps its width when the server names no kind, so that the labels stay in line.
pub(crate) fn render_symbol_icon(
    kind: Option<CompletionItemKind>,
    kind_name: fn(CompletionItemKind) -> &'static str,
    item_index: usize,
    cx: &App,
) -> AnyElement {
    let slot = div().flex_none().size(IconSize::Small.rems());
    let Some(kind) = kind else {
        return slot.into_any_element();
    };
    let (path, color) = symbol_icon(kind);
    slot.id(("completion-symbol", item_index))
        .debug_selector(move || path.to_string())
        .tooltip(Tooltip::text(kind_name(kind)))
        .child(
            Icon::from_path(path)
                .size(IconSize::Small)
                .color(Color::Custom(color.color(cx.theme().appearance))),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(first: Hsla, second: Hsla) -> f32 {
        let luminance = |color: Hsla| {
            let color = gpui::Rgba::from(color);
            let channel = |value: f32| {
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
        };
        let (first, second) = (luminance(first), luminance(second));
        (first.max(second) + 0.05) / (first.min(second) + 0.05)
    }

    #[test]
    fn test_symbol_colors_are_legible_in_both_appearances() {
        let colors = [
            SymbolColor::Callable,
            SymbolColor::Member,
            SymbolColor::Variable,
            SymbolColor::Constant,
            SymbolColor::Type,
            SymbolColor::Contract,
            SymbolColor::Container,
            SymbolColor::Word,
        ];
        for color in colors {
            let dark = contrast(color.color(Appearance::Dark), rgb(0x263238).into());
            assert!(dark >= 3., "{color:?} on dark: {dark}");
            let light = contrast(color.color(Appearance::Light), rgb(0xfafafa).into());
            assert!(light >= 3., "{color:?} on light: {light}");
        }
    }

    #[test]
    fn test_every_symbol_icon_has_its_file() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        for number in 1..=25 {
            let kind: CompletionItemKind =
                serde_json::from_value(serde_json::json!(number)).expect("a completion item kind");
            let (path, _) = symbol_icon(kind);
            assert!(assets.join(path).exists(), "{path}");
        }
    }
}
