//! Feather: the picture behind the code and the tool windows.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings_macros::{MergeFrom, with_fallible_options};

#[with_fallible_options]
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug)]
pub struct BackgroundImagesContent {
    /// The image behind the editor and the tool windows.
    pub editor_and_tools: Option<BackgroundImageContent>,
    /// The image in the window while no file is open.
    pub empty_frame: Option<BackgroundImageContent>,
}

#[with_fallible_options]
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug)]
pub struct BackgroundImageContent {
    /// The path of a picture, or its address on the web. In the settings of a project, a path can
    /// start at the folder of the project, and an address on the web is not loaded. No image when
    /// it is empty.
    ///
    /// Default: ""
    pub image: Option<String>,
    /// How much of the picture is seen, from 0 to 100.
    ///
    /// Default: 15
    #[schemars(range(min = 0, max = 100))]
    pub opacity: Option<u32>,
    /// How the picture fills the window.
    ///
    /// Default: scale
    pub fill: Option<BackgroundImageFill>,
    /// Where the picture lies when it is not as large as the window.
    ///
    /// Default: center
    pub place: Option<BackgroundImagePlace>,
    /// Whether left and right are changed.
    ///
    /// Default: false
    pub mirror_horizontally: Option<bool>,
    /// Whether top and bottom are changed.
    ///
    /// Default: false
    pub mirror_vertically: Option<bool>,
}

/// How a background image fills the window.
#[derive(
    Copy,
    Clone,
    Debug,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundImageFill {
    /// One copy in its own size.
    Once,
    /// One copy, made as large as the window.
    #[default]
    Scale,
    /// Copies in their own size, side by side.
    Tile,
}

/// Where a background image lies.
#[derive(
    Copy,
    Clone,
    Debug,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundImagePlace {
    TopLeft,
    Top,
    TopRight,
    Left,
    #[default]
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}
