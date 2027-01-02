//! Screenshot coordinate safety primitives for the browser plane.
//!
//! This module deliberately contains no browser or CDP calls.  The browser adapter
//! supplies the two observations surrounding a viewport capture, and this module
//! accepts a capture only when the observations form one coherent bracket.  Keeping
//! validation and mapping here makes it possible for the adapter to reject bad
//! screenshot metadata before it retains clickable state or dispatches input.

use base64::{engine::general_purpose::STANDARD, Engine};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

/// The maximum UTF-8 byte length of a canonical base64 screenshot.
pub const MAX_ENCODED_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// CSS coordinates are quantized to 1/64 CSS pixel before input dispatch.
pub const CSS_PIXEL_SUBDIVISIONS: f64 = 64.0;

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// Closed coordinate rejection reasons from the browser-plane wire contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidCoordinatesReason {
    PointOutOfBounds,
    NonFiniteMetadata,
    NonPositiveDimensions,
    ConversionFailure,
    /// The caller addressed a differently-sized copy of the image.
    ///
    /// A pixel coordinate means nothing without the image it indexes, and the
    /// two sizes disagreeing is the only evidence available that the caller was
    /// looking at a different one. It is worth refusing rather than scaling,
    /// because a coordinate from a copy this module never produced cannot be
    /// mapped: nothing here knows how that copy was derived.
    ImageSizeMismatch,
}

impl InvalidCoordinatesReason {
    /// What the caller should do, rather than what went wrong.
    ///
    /// A caller told only the name of a rejection still has to work out the
    /// remedy, and the natural guess after a coordinate rejection is to try a
    /// different coordinate, which does not help for any of these.
    pub const fn remedy(self) -> &'static str {
        match self {
            Self::PointOutOfBounds => {
                "address a pixel inside the declared image: 0 <= x < image_width_px and \
                 0 <= y < image_height_px"
            }
            Self::NonFiniteMetadata | Self::ConversionFailure => {
                "Points on this screenshot can't be matched to the page any more. Take a new screenshot and choose the point again."
            }
            Self::NonPositiveDimensions => {
                "This screenshot is empty, so no point on it can be used. Take a new screenshot."
            }
            Self::ImageSizeMismatch => {
                "send coordinates in the space of the image this module declared, and pass its \
                 image_width_px and image_height_px. If a model was shown a resized copy, \
                 multiply its coordinates by declared/shown before sending them."
            }
        }
    }

    /// The caller-visible wire spelling of this reason.
    pub const fn reason_code(self) -> &'static str {
        match self {
            Self::PointOutOfBounds => "point_out_of_bounds",
            Self::NonFiniteMetadata => "non_finite_metadata",
            Self::NonPositiveDimensions => "non_positive_dimensions",
            Self::ConversionFailure => "conversion_failure",
            Self::ImageSizeMismatch => "image_size_mismatch",
        }
    }
}

impl fmt::Display for InvalidCoordinatesReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason_code())
    }
}

/// Errors selected while validating a screenshot or mapping a pixel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordinateError {
    /// The metadata or point cannot be converted into a safe CSS coordinate.
    InvalidCoordinates { reason: InvalidCoordinatesReason },
    /// The canonical base64 field exceeded the wire bound.
    ImageTooLarge {
        encoded_bytes: usize,
        bound_bytes: usize,
    },
    /// Chromium supplied something else than one whole, still picture.
    CdpFailure,
}

impl CoordinateError {
    pub const fn invalid(reason: InvalidCoordinatesReason) -> Self {
        Self::InvalidCoordinates { reason }
    }

    /// Return the wire outcome for callers that serialize this error.
    pub const fn outcome(&self) -> &'static str {
        match self {
            Self::InvalidCoordinates { .. } => "invalid_coordinates",
            Self::ImageTooLarge { .. } => "image_too_large",
            Self::CdpFailure => "internal_error",
        }
    }

    /// Return the detail reason code when this error has one.
    pub const fn reason_code(&self) -> Option<&'static str> {
        match self {
            Self::InvalidCoordinates { reason } => Some(reason.reason_code()),
            Self::ImageTooLarge { .. } | Self::CdpFailure => None,
        }
    }
}

impl fmt::Display for CoordinateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCoordinates { reason } => write!(f, "invalid_coordinates: {reason}"),
            Self::ImageTooLarge {
                encoded_bytes,
                bound_bytes,
            } => write!(f, "image_too_large: {encoded_bytes} > {bound_bytes}"),
            Self::CdpFailure => f.write_str("internal_error: cdp_failure"),
        }
    }
}

impl std::error::Error for CoordinateError {}

/// A stale retained screenshot reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleSnapshotReason {
    DocumentEpochChanged,
    ViewportTransformChanged,
    SnapshotKindMismatch,
    SnapshotEvicted,
    SessionEnded,
}

impl StaleSnapshotReason {
    pub const fn reason_code(self) -> &'static str {
        match self {
            Self::DocumentEpochChanged => "document_epoch_changed",
            Self::ViewportTransformChanged => "viewport_transform_changed",
            Self::SnapshotKindMismatch => "snapshot_kind_mismatch",
            Self::SnapshotEvicted => "snapshot_evicted",
            Self::SessionEnded => "session_ended",
        }
    }
}

impl fmt::Display for StaleSnapshotReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason_code())
    }
}

/// The axis-aligned rectangle accepted by CDP Input, in CSS coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputRect {
    pub x_input_css: f64,
    pub y_input_css: f64,
    pub width_input_css: f64,
    pub height_input_css: f64,
}

impl InputRect {
    pub const fn new(
        x_input_css: f64,
        y_input_css: f64,
        width_input_css: f64,
        height_input_css: f64,
    ) -> Self {
        Self {
            x_input_css,
            y_input_css,
            width_input_css,
            height_input_css,
        }
    }

    fn right(self) -> Option<f64> {
        let right = self.x_input_css + self.width_input_css;
        right.is_finite().then_some(right)
    }

    fn bottom(self) -> Option<f64> {
        let bottom = self.y_input_css + self.height_input_css;
        bottom.is_finite().then_some(bottom)
    }
}

/// The six transform inputs retained by a screenshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransformInputs {
    pub x_input_css: f64,
    pub y_input_css: f64,
    pub width_input_css: f64,
    pub height_input_css: f64,
    pub device_scale_factor: f64,
    pub visual_viewport_scale: f64,
}

impl TransformInputs {
    pub const fn new(
        input_rect: InputRect,
        device_scale_factor: f64,
        visual_viewport_scale: f64,
    ) -> Self {
        Self {
            x_input_css: input_rect.x_input_css,
            y_input_css: input_rect.y_input_css,
            width_input_css: input_rect.width_input_css,
            height_input_css: input_rect.height_input_css,
            device_scale_factor,
            visual_viewport_scale,
        }
    }

    pub const fn from_values(
        x_input_css: f64,
        y_input_css: f64,
        width_input_css: f64,
        height_input_css: f64,
        device_scale_factor: f64,
        visual_viewport_scale: f64,
    ) -> Self {
        Self {
            x_input_css,
            y_input_css,
            width_input_css,
            height_input_css,
            device_scale_factor,
            visual_viewport_scale,
        }
    }

    pub const fn input_rect(self) -> InputRect {
        InputRect::new(
            self.x_input_css,
            self.y_input_css,
            self.width_input_css,
            self.height_input_css,
        )
    }

    /// Compare every transform input by its binary64 bit pattern.
    pub fn bitwise_eq(self, other: Self) -> bool {
        self.x_input_css.to_bits() == other.x_input_css.to_bits()
            && self.y_input_css.to_bits() == other.y_input_css.to_bits()
            && self.width_input_css.to_bits() == other.width_input_css.to_bits()
            && self.height_input_css.to_bits() == other.height_input_css.to_bits()
            && self.device_scale_factor.to_bits() == other.device_scale_factor.to_bits()
            && self.visual_viewport_scale.to_bits() == other.visual_viewport_scale.to_bits()
    }

    /// Validate metadata that is required for every screenshot transform.
    pub fn validate(self) -> Result<(), CoordinateError> {
        let values = [
            self.x_input_css,
            self.y_input_css,
            self.width_input_css,
            self.height_input_css,
            self.device_scale_factor,
            self.visual_viewport_scale,
        ];
        if values.iter().any(|value| !value.is_finite()) {
            return Err(CoordinateError::invalid(
                InvalidCoordinatesReason::NonFiniteMetadata,
            ));
        }
        if self.width_input_css <= 0.0
            || self.height_input_css <= 0.0
            || self.device_scale_factor <= 0.0
            || self.visual_viewport_scale <= 0.0
        {
            return Err(CoordinateError::invalid(
                InvalidCoordinatesReason::NonPositiveDimensions,
            ));
        }
        // The half-open bounds are themselves part of the conversion.  An
        // overflowing right or bottom edge cannot be used safely even though
        // each individual metadata value is finite.
        if self.input_rect().right().is_none() || self.input_rect().bottom().is_none() {
            return Err(CoordinateError::invalid(
                InvalidCoordinatesReason::ConversionFailure,
            ));
        }
        Ok(())
    }

    /// Validate transform metadata and the four mapped corner pixel centers.
    pub fn validate_for_image(
        self,
        image_width_px: u32,
        image_height_px: u32,
    ) -> Result<(), CoordinateError> {
        self.validate()?;
        if image_width_px == 0 || image_height_px == 0 {
            return Err(CoordinateError::invalid(
                InvalidCoordinatesReason::NonPositiveDimensions,
            ));
        }
        let last_x = image_width_px - 1;
        let last_y = image_height_px - 1;
        for (x_px, y_px) in [(0, 0), (last_x, 0), (0, last_y), (last_x, last_y)] {
            map_pixel_center(self, image_width_px, image_height_px, x_px, y_px)?;
        }
        Ok(())
    }
}

/// A document identity/version and the transform-invalidation generation read together.
/// The document epoch changes when the page document is replaced; the generation
/// changes when viewport geometry changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportObservation {
    pub document_epoch: u64,
    pub transform: TransformInputs,
    /// A browser adapter increments this when a scroll, resize, zoom, or
    /// visual-viewport event changes the captured transform.  The generation
    /// closes the gap where an event is observed even if a later read happens
    /// to contain numerically equal values.
    pub transform_invalidation_generation: u64,
}

impl ViewportObservation {
    pub const fn new(document_epoch: u64, transform: TransformInputs) -> Self {
        Self {
            document_epoch,
            transform,
            transform_invalidation_generation: 0,
        }
    }

    pub const fn with_invalidation_generation(mut self, generation: u64) -> Self {
        self.transform_invalidation_generation = generation;
        self
    }

    pub fn coherent_with(self, other: Self, invalidation_observed: bool) -> bool {
        self.document_epoch == other.document_epoch
            && self.transform.bitwise_eq(other.transform)
            && self.transform_invalidation_generation == other.transform_invalidation_generation
            && !invalidation_observed
    }
}

/// A screenshot payload obtained from Chromium before validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenshotPayload {
    pub image_b64: String,
    pub image_width_px: u32,
    pub image_height_px: u32,
}

impl ScreenshotPayload {
    pub fn new(image_b64: impl Into<String>, image_width_px: u32, image_height_px: u32) -> Self {
        Self {
            image_b64: image_b64.into(),
            image_width_px,
            image_height_px,
        }
    }
}

/// An encoding a screenshot can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Webp,
    Jpeg,
}

impl ImageFormat {
    pub const fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Webp => "image/webp",
            Self::Jpeg => "image/jpeg",
        }
    }
}

/// The bytes of one whole, still picture from the browser, with the format and
/// the dimensions its own headers give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedImage {
    format: ImageFormat,
    bytes: Vec<u8>,
    width_px: u32,
    height_px: u32,
}

impl ValidatedImage {
    pub const fn format(&self) -> ImageFormat {
        self.format
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    pub const fn width_px(&self) -> u32 {
        self.width_px
    }

    pub const fn height_px(&self) -> u32 {
        self.height_px
    }

    fn require_dimensions(&self, width_px: u32, height_px: u32) -> Result<(), CoordinateError> {
        if width_px == 0 || height_px == 0 {
            return Err(CoordinateError::invalid(
                InvalidCoordinatesReason::NonPositiveDimensions,
            ));
        }
        if self.width_px != width_px || self.height_px != height_px {
            return Err(CoordinateError::CdpFailure);
        }
        Ok(())
    }
}

/// A coherent, validated capture that has not yet been retained.
#[derive(Debug, Clone, PartialEq)]
pub struct CoherentScreenshot {
    image: ValidatedImage,
    pub document_epoch: u64,
    pub transform: TransformInputs,
    pub transform_invalidation_generation: u64,
}

impl CoherentScreenshot {
    pub(crate) fn encode_image(&self) -> String {
        encode_base64(self.image.as_bytes())
    }

    pub fn into_snapshot(
        self,
        snapshot_id: impl Into<String>,
        source_origin: impl Into<String>,
    ) -> ScreenshotSnapshot {
        ScreenshotSnapshot {
            snapshot_id: snapshot_id.into(),
            document_epoch: self.document_epoch,
            source_origin: source_origin.into(),
            source_document: None,
            frame_documents: Vec::new(),
            image_width_px: self.image.width_px(),
            image_height_px: self.image.height_px(),
            input_rect: self.transform.input_rect(),
            device_scale_factor: self.transform.device_scale_factor,
            visual_viewport_scale: self.transform.visual_viewport_scale,
            image: Arc::new(self.image),
            transform_invalidation_generation: self.transform_invalidation_generation,
        }
    }
}

/// A retained clickable screenshot and all inputs needed to reuse its mapping.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenshotSnapshot {
    pub snapshot_id: String,
    pub document_epoch: u64,
    pub source_origin: String,
    /// The browser-reported document the image was captured from; see
    /// `CommittedDocument`. `None` when the capture did not record one, which
    /// no action will trust.
    pub source_document: Option<crate::snapshot_store::CommittedDocument>,
    pub frame_documents: Vec<crate::snapshot_store::FrameDocument>,
    pub image_width_px: u32,
    pub image_height_px: u32,
    pub input_rect: InputRect,
    pub device_scale_factor: f64,
    pub visual_viewport_scale: f64,
    // Sharing a snapshot must not copy its bitmap. The wire encoding belongs
    // to the reply, not to the clickable snapshot.
    image: Arc<ValidatedImage>,
    pub transform_invalidation_generation: u64,
}

impl ScreenshotSnapshot {
    /// Construct and validate a retained screenshot from its wire fields.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        snapshot_id: impl Into<String>,
        document_epoch: u64,
        source_origin: impl Into<String>,
        image_b64: impl Into<String>,
        image_width_px: u32,
        image_height_px: u32,
        input_rect: InputRect,
        device_scale_factor: f64,
        visual_viewport_scale: f64,
    ) -> Result<Self, CoordinateError> {
        Self::new_with_generation(
            snapshot_id,
            document_epoch,
            source_origin,
            image_b64,
            image_width_px,
            image_height_px,
            input_rect,
            device_scale_factor,
            visual_viewport_scale,
            0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_generation(
        snapshot_id: impl Into<String>,
        document_epoch: u64,
        source_origin: impl Into<String>,
        image_b64: impl Into<String>,
        image_width_px: u32,
        image_height_px: u32,
        input_rect: InputRect,
        device_scale_factor: f64,
        visual_viewport_scale: f64,
        transform_invalidation_generation: u64,
    ) -> Result<Self, CoordinateError> {
        let image_b64 = image_b64.into();
        let image = validate_image_base64(&image_b64, image_width_px, image_height_px)?;
        let transform =
            TransformInputs::new(input_rect, device_scale_factor, visual_viewport_scale);
        transform.validate_for_image(image_width_px, image_height_px)?;
        Ok(Self {
            snapshot_id: snapshot_id.into(),
            document_epoch,
            source_origin: source_origin.into(),
            source_document: None,
            frame_documents: Vec::new(),
            image_width_px,
            image_height_px,
            input_rect,
            device_scale_factor,
            visual_viewport_scale,
            image: Arc::new(image),
            transform_invalidation_generation,
        })
    }

    pub fn image_bytes(&self) -> &[u8] {
        self.image.as_bytes()
    }

    pub fn image_format(&self) -> ImageFormat {
        self.image.format()
    }

    pub fn transform(&self) -> TransformInputs {
        TransformInputs::new(
            self.input_rect,
            self.device_scale_factor,
            self.visual_viewport_scale,
        )
    }

    /// Validate the snapshot immediately before a point click.
    pub fn validate_for_click(
        &self,
        current: ViewportObservation,
        session_ended: bool,
    ) -> Result<(), StaleSnapshotReason> {
        if session_ended {
            return Err(StaleSnapshotReason::SessionEnded);
        }
        if self.document_epoch != current.document_epoch {
            return Err(StaleSnapshotReason::DocumentEpochChanged);
        }
        if self.transform_invalidation_generation != current.transform_invalidation_generation
            || !self.transform().bitwise_eq(current.transform)
        {
            return Err(StaleSnapshotReason::ViewportTransformChanged);
        }
        Ok(())
    }

    pub fn map_pixel<X, Y>(&self, x_px: X, y_px: Y) -> Result<PixelCenter, CoordinateError>
    where
        X: TryInto<i128> + Copy,
        Y: TryInto<i128> + Copy,
    {
        map_pixel_center(
            self.transform(),
            self.image_width_px,
            self.image_height_px,
            x_px,
            y_px,
        )
    }
}

/// The CSS location of a mapped image-pixel center.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelCenter {
    pub x_css: f64,
    pub y_css: f64,
}

impl PixelCenter {
    pub const fn new(x_css: f64, y_css: f64) -> Self {
        Self { x_css, y_css }
    }

    pub const fn tuple(self) -> (f64, f64) {
        (self.x_css, self.y_css)
    }
}

/// Validate that two viewport reads bracket one unchanged capture, then validate
/// the picture itself.  No retained screenshot is produced on any rejection.
pub fn capture_screenshot(
    before: ViewportObservation,
    payload: ScreenshotPayload,
    after: ViewportObservation,
    invalidation_observed: bool,
) -> Result<CoherentScreenshot, CoordinateError> {
    before.transform.validate()?;
    after.transform.validate()?;

    if !before.coherent_with(after, invalidation_observed) {
        return Err(CoordinateError::invalid(
            InvalidCoordinatesReason::ConversionFailure,
        ));
    }

    let image = validate_image_base64(
        &payload.image_b64,
        payload.image_width_px,
        payload.image_height_px,
    )?;
    coherent_screenshot(before, image)
}

pub(crate) fn capture_validated_screenshot(
    before: ViewportObservation,
    image: ValidatedImage,
    after: ViewportObservation,
    invalidation_observed: bool,
) -> Result<CoherentScreenshot, CoordinateError> {
    before.transform.validate()?;
    after.transform.validate()?;
    if !before.coherent_with(after, invalidation_observed) {
        return Err(CoordinateError::invalid(
            InvalidCoordinatesReason::ConversionFailure,
        ));
    }
    coherent_screenshot(before, image)
}

fn coherent_screenshot(
    before: ViewportObservation,
    image: ValidatedImage,
) -> Result<CoherentScreenshot, CoordinateError> {
    before
        .transform
        .validate_for_image(image.width_px(), image.height_px())?;

    Ok(CoherentScreenshot {
        image,
        document_epoch: before.document_epoch,
        transform: before.transform,
        transform_invalidation_generation: before.transform_invalidation_generation,
    })
}

/// A source capable of providing the two reads and a visual-viewport capture.
///
/// The adapter's invalidation generation is sampled on both sides of the capture;
/// a generation change is therefore rejected even if the final numeric transform
/// happens to equal the initial one.
pub trait ViewportCaptureBackend {
    type Error;

    fn read_viewport_state(&mut self) -> Result<ViewportObservation, Self::Error>;
    fn capture_visual_viewport(&mut self) -> Result<ScreenshotPayload, Self::Error>;

    fn transform_invalidation_generation(&self) -> u64 {
        0
    }
}

/// Capture through a browser adapter, retrying only an incoherent bracket.
pub fn capture_from_backend<B>(
    backend: &mut B,
    max_attempts: usize,
    snapshot_id: impl Into<String>,
    source_origin: impl Into<String>,
) -> Result<ScreenshotSnapshot, CoordinateError>
where
    B: ViewportCaptureBackend,
    B::Error: fmt::Debug,
{
    let attempts = max_attempts.max(1);
    let snapshot_id = snapshot_id.into();
    let source_origin = source_origin.into();

    for attempt in 0..attempts {
        let mut before = backend
            .read_viewport_state()
            .map_err(|_| CoordinateError::CdpFailure)?;
        before.transform_invalidation_generation = backend.transform_invalidation_generation();
        before.transform.validate()?;

        let payload = backend
            .capture_visual_viewport()
            .map_err(|_| CoordinateError::CdpFailure)?;

        let mut after = backend
            .read_viewport_state()
            .map_err(|_| CoordinateError::CdpFailure)?;
        after.transform_invalidation_generation = backend.transform_invalidation_generation();

        match capture_screenshot(before, payload, after, false) {
            Ok(capture) => return Ok(capture.into_snapshot(&snapshot_id, &source_origin)),
            Err(CoordinateError::InvalidCoordinates {
                reason: InvalidCoordinatesReason::ConversionFailure,
            }) if attempt + 1 < attempts => continue,
            Err(error) => return Err(error),
        }
    }

    Err(CoordinateError::invalid(
        InvalidCoordinatesReason::ConversionFailure,
    ))
}

/// A small session-scoped store for retained clickable screenshots.
#[derive(Debug)]
pub struct ScreenshotStore {
    max_count: usize,
    snapshots: BTreeMap<String, ScreenshotSnapshot>,
    insertion_order: Vec<String>,
    transform_invalidation_generation: u64,
    session_ended: bool,
}

impl ScreenshotStore {
    pub fn new(max_count: usize) -> Result<Self, CoordinateError> {
        if max_count == 0 {
            return Err(CoordinateError::invalid(
                InvalidCoordinatesReason::NonPositiveDimensions,
            ));
        }
        Ok(Self {
            max_count,
            snapshots: BTreeMap::new(),
            insertion_order: Vec::new(),
            transform_invalidation_generation: 0,
            session_ended: false,
        })
    }

    pub fn len(&self) -> usize {
        self.snapshots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }

    pub fn transform_invalidation_generation(&self) -> u64 {
        self.transform_invalidation_generation
    }

    /// Retain only an already validated screenshot.  The store is not touched by
    /// validation failures, so rejected captures cannot leave clickable state.
    pub fn retain(&mut self, mut snapshot: ScreenshotSnapshot) -> Result<(), CoordinateError> {
        if self.session_ended {
            return Err(CoordinateError::invalid(
                InvalidCoordinatesReason::ConversionFailure,
            ));
        }
        snapshot
            .image
            .require_dimensions(snapshot.image_width_px, snapshot.image_height_px)?;
        snapshot
            .transform()
            .validate_for_image(snapshot.image_width_px, snapshot.image_height_px)?;
        snapshot.transform_invalidation_generation = self.transform_invalidation_generation;
        if self.snapshots.contains_key(&snapshot.snapshot_id) {
            self.snapshots
                .insert(snapshot.snapshot_id.clone(), snapshot);
            return Ok(());
        }
        if self.snapshots.len() >= self.max_count {
            let Some(oldest) = self.insertion_order.first().cloned() else {
                return Err(CoordinateError::invalid(
                    InvalidCoordinatesReason::ConversionFailure,
                ));
            };
            self.snapshots.remove(&oldest);
            self.insertion_order.remove(0);
        }
        self.insertion_order.push(snapshot.snapshot_id.clone());
        self.snapshots
            .insert(snapshot.snapshot_id.clone(), snapshot);
        Ok(())
    }

    pub fn get(&self, snapshot_id: &str) -> Option<&ScreenshotSnapshot> {
        self.snapshots.get(snapshot_id)
    }

    pub fn remove(&mut self, snapshot_id: &str) -> Option<ScreenshotSnapshot> {
        let removed = self.snapshots.remove(snapshot_id);
        if removed.is_some() {
            self.insertion_order.retain(|id| id != snapshot_id);
        }
        removed
    }

    /// Mark every retained screenshot stale after a transform-changing event.
    pub fn invalidate_transform(&mut self) {
        self.transform_invalidation_generation =
            self.transform_invalidation_generation.wrapping_add(1);
    }

    pub fn end_session(&mut self) {
        self.session_ended = true;
    }

    pub fn validate_for_click(
        &self,
        snapshot_id: &str,
        current: ViewportObservation,
    ) -> Result<&ScreenshotSnapshot, StaleSnapshotReason> {
        if self.session_ended {
            return Err(StaleSnapshotReason::SessionEnded);
        }
        let snapshot = self
            .snapshots
            .get(snapshot_id)
            .ok_or(StaleSnapshotReason::SnapshotEvicted)?;
        if snapshot.transform_invalidation_generation != self.transform_invalidation_generation {
            return Err(StaleSnapshotReason::ViewportTransformChanged);
        }
        snapshot
            .validate_for_click(current, self.session_ended)
            .map(|()| snapshot)
    }

    /// Validate the retained kind before looking at transform state.
    pub fn validate_kind(
        &self,
        snapshot_id: &str,
        kind: SnapshotKind,
    ) -> Result<(), StaleSnapshotReason> {
        if !self.snapshots.contains_key(snapshot_id) {
            return Err(StaleSnapshotReason::SnapshotEvicted);
        }
        if kind != SnapshotKind::Screenshot {
            return Err(StaleSnapshotReason::SnapshotKindMismatch);
        }
        Ok(())
    }
}

/// Snapshot kinds used by the shared retention layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKind {
    Ax,
    DomFull,
    Screenshot,
}

/// Strict RFC 4648 base64 plus image structure and dimension validation.
pub fn validate_image_base64(
    encoded: &str,
    expected_width_px: u32,
    expected_height_px: u32,
) -> Result<ValidatedImage, CoordinateError> {
    if expected_width_px == 0 || expected_height_px == 0 {
        return Err(CoordinateError::invalid(
            InvalidCoordinatesReason::NonPositiveDimensions,
        ));
    }
    let image = validate_image_base64_dimensions(encoded)?;
    image.require_dimensions(expected_width_px, expected_height_px)?;
    Ok(image)
}

/// Validate a browser-produced PNG or WebP and read its dimensions from its headers.
pub fn validate_image_base64_dimensions(encoded: &str) -> Result<ValidatedImage, CoordinateError> {
    if encoded.len() > MAX_ENCODED_IMAGE_BYTES {
        return Err(CoordinateError::ImageTooLarge {
            encoded_bytes: encoded.len(),
            bound_bytes: MAX_ENCODED_IMAGE_BYTES,
        });
    }

    let bytes = decode_canonical_base64(encoded).ok_or(CoordinateError::CdpFailure)?;
    let (format, size) = if bytes.starts_with(&PNG_SIGNATURE) {
        (ImageFormat::Png, validate_png_bytes(&bytes).ok())
    } else {
        (ImageFormat::Webp, crate::webp::still_picture_size(&bytes))
    };
    let (width_px, height_px) = size.ok_or(CoordinateError::CdpFailure)?;
    Ok(ValidatedImage {
        format,
        bytes,
        width_px,
        height_px,
    })
}

/// Encode bytes using the exact canonical base64 representation accepted above.
pub fn encode_base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

fn decode_canonical_base64(input: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(input)
        .ok()
        // Keep decoding restricted to the same padded canonical form as the
        // encoder, even if the engine's acceptance rules become more permissive.
        .filter(|bytes| STANDARD.encode(bytes) == input)
}

fn validate_png_bytes(bytes: &[u8]) -> Result<(u32, u32), ()> {
    if bytes.len() < PNG_SIGNATURE.len() || bytes[..PNG_SIGNATURE.len()] != PNG_SIGNATURE {
        return Err(());
    }
    let mut offset = PNG_SIGNATURE.len();
    let mut seen_ihdr = false;
    let mut seen_idat = false;
    let mut seen_iend = false;
    let mut width = None;
    let mut height = None;

    while offset < bytes.len() {
        if bytes.len() - offset < 12 {
            return Err(());
        }
        let length =
            u32::from_be_bytes(bytes[offset..offset + 4].try_into().map_err(|_| ())?) as usize;
        let chunk_end = offset
            .checked_add(12)
            .and_then(|value| value.checked_add(length))
            .ok_or(())?;
        if chunk_end > bytes.len() {
            return Err(());
        }
        let chunk_type = &bytes[offset + 4..offset + 8];
        if !chunk_type.iter().all(|byte| byte.is_ascii_alphabetic())
            || chunk_type[2].is_ascii_lowercase()
        {
            return Err(());
        }
        let data_start = offset + 8;
        let data_end = data_start + length;
        let data = &bytes[data_start..data_end];
        let stored_crc = u32::from_be_bytes(bytes[data_end..chunk_end].try_into().map_err(|_| ())?);
        let mut crc_input = Vec::with_capacity(4 + data.len());
        crc_input.extend_from_slice(chunk_type);
        crc_input.extend_from_slice(data);
        if png_crc32(&crc_input) != stored_crc {
            return Err(());
        }

        match chunk_type {
            b"IHDR" => {
                if seen_ihdr || offset != PNG_SIGNATURE.len() || length != 13 {
                    return Err(());
                }
                let chunk_width = u32::from_be_bytes(data[0..4].try_into().map_err(|_| ())?);
                let chunk_height = u32::from_be_bytes(data[4..8].try_into().map_err(|_| ())?);
                if chunk_width == 0 || chunk_height == 0 || !valid_ihdr(data) {
                    return Err(());
                }
                width = Some(chunk_width);
                height = Some(chunk_height);
                seen_ihdr = true;
            }
            b"IDAT" => {
                if !seen_ihdr || seen_iend {
                    return Err(());
                }
                seen_idat = true;
            }
            b"IEND" => {
                if !seen_ihdr || !seen_idat || seen_iend || length != 0 {
                    return Err(());
                }
                seen_iend = true;
                if chunk_end != bytes.len() {
                    return Err(());
                }
            }
            _ => {
                if !seen_ihdr || seen_iend {
                    return Err(());
                }
            }
        }
        offset = chunk_end;
    }

    if !seen_ihdr || !seen_idat || !seen_iend {
        return Err(());
    }
    match (width, height) {
        (Some(width), Some(height)) => Ok((width, height)),
        _ => Err(()),
    }
}

fn valid_ihdr(data: &[u8]) -> bool {
    if data.len() != 13 {
        return false;
    }
    let bit_depth = data[8];
    let color_type = data[9];
    let compression = data[10];
    let filter = data[11];
    let interlace = data[12];
    if compression != 0 || filter != 0 || interlace > 1 {
        return false;
    }
    match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        4 | 6 => matches!(bit_depth, 8 | 16),
        _ => false,
    }
}

fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Round a finite CSS coordinate to the nearest 1/64 pixel, with ties toward
/// positive infinity (including negative values).
pub fn round_css_pixel(value: f64) -> Result<f64, CoordinateError> {
    if !value.is_finite() {
        return Err(CoordinateError::invalid(
            InvalidCoordinatesReason::ConversionFailure,
        ));
    }
    let scaled = value * CSS_PIXEL_SUBDIVISIONS;
    if !scaled.is_finite() {
        return Err(CoordinateError::invalid(
            InvalidCoordinatesReason::ConversionFailure,
        ));
    }
    let lower = scaled.floor();
    let fraction = scaled - lower;
    let units = if fraction >= 0.5 { lower + 1.0 } else { lower };
    let rounded = units / CSS_PIXEL_SUBDIVISIONS;
    rounded
        .is_finite()
        .then_some(rounded)
        .ok_or_else(|| CoordinateError::invalid(InvalidCoordinatesReason::ConversionFailure))
}

/// Map the addressed image-pixel center through the retained transform.
pub fn map_pixel_center<X, Y>(
    transform: TransformInputs,
    image_width_px: u32,
    image_height_px: u32,
    x_px: X,
    y_px: Y,
) -> Result<PixelCenter, CoordinateError>
where
    X: TryInto<i128> + Copy,
    Y: TryInto<i128> + Copy,
{
    transform.validate()?;
    if image_width_px == 0 || image_height_px == 0 {
        return Err(CoordinateError::invalid(
            InvalidCoordinatesReason::NonPositiveDimensions,
        ));
    }
    let x_px: i128 = x_px
        .try_into()
        .ok()
        .ok_or_else(|| CoordinateError::invalid(InvalidCoordinatesReason::PointOutOfBounds))?;
    let y_px: i128 = y_px
        .try_into()
        .ok()
        .ok_or_else(|| CoordinateError::invalid(InvalidCoordinatesReason::PointOutOfBounds))?;
    if x_px < 0
        || y_px < 0
        || x_px >= i128::from(image_width_px)
        || y_px >= i128::from(image_height_px)
    {
        return Err(CoordinateError::invalid(
            InvalidCoordinatesReason::PointOutOfBounds,
        ));
    }

    let x_ratio = (x_px as f64 + 0.5) * transform.width_input_css / f64::from(image_width_px);
    let y_ratio = (y_px as f64 + 0.5) * transform.height_input_css / f64::from(image_height_px);
    let x_unrounded = transform.x_input_css + x_ratio;
    let y_unrounded = transform.y_input_css + y_ratio;
    if !x_ratio.is_finite()
        || !y_ratio.is_finite()
        || !x_unrounded.is_finite()
        || !y_unrounded.is_finite()
    {
        return Err(CoordinateError::invalid(
            InvalidCoordinatesReason::ConversionFailure,
        ));
    }
    let x_css = round_css_pixel(x_unrounded)?;
    let y_css = round_css_pixel(y_unrounded)?;
    let rect = transform.input_rect();
    let right = rect
        .right()
        .ok_or_else(|| CoordinateError::invalid(InvalidCoordinatesReason::ConversionFailure))?;
    let bottom = rect
        .bottom()
        .ok_or_else(|| CoordinateError::invalid(InvalidCoordinatesReason::ConversionFailure))?;
    if x_css < rect.x_input_css || x_css >= right || y_css < rect.y_input_css || y_css >= bottom {
        return Err(CoordinateError::invalid(
            InvalidCoordinatesReason::ConversionFailure,
        ));
    }
    Ok(PixelCenter::new(x_css, y_css))
}

/// Explicit tuple-returning spelling useful to CDP adapters.
pub fn map_pixel_to_css<X, Y>(
    transform: TransformInputs,
    image_width_px: u32,
    image_height_px: u32,
    x_px: X,
    y_px: Y,
) -> Result<(f64, f64), CoordinateError>
where
    X: TryInto<i128> + Copy,
    Y: TryInto<i128> + Copy,
{
    map_pixel_center(transform, image_width_px, image_height_px, x_px, y_px).map(PixelCenter::tuple)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transform() -> TransformInputs {
        TransformInputs::from_values(10.0, 20.0, 100.0, 50.0, 2.0, 1.25)
    }

    fn png_1x1() -> Vec<u8> {
        // A valid RGBA 1x1 PNG.  The validator intentionally checks structure
        // and CRCs without decoding pixels, so this compact fixture is enough.
        const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
        let mut bytes = Vec::new();
        let encoded = PNG.as_bytes();
        for quartet in encoded.chunks(4) {
            bytes.extend(decode_canonical_base64(std::str::from_utf8(quartet).unwrap()).unwrap());
        }
        bytes
    }

    #[test]
    fn base64_encoding_uses_canonical_standard_padding() {
        let binary = (0u8..=u8::MAX).collect::<Vec<_>>();
        for (bytes, expected) in [
            (&b""[..], ""),
            (&b"f"[..], "Zg=="),
            (&b"fo"[..], "Zm8="),
            (&b"foo"[..], "Zm9v"),
            (
                binary.as_slice(),
                "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4vMDEyMzQ1Njc4OTo7PD0+P0BBQkNERUZHSElKS0xNTk9QUVJTVFVWV1hZWltcXV5fYGFiY2RlZmdoaWprbG1ub3BxcnN0dXZ3eHl6e3x9fn+AgYKDhIWGh4iJiouMjY6PkJGSk5SVlpeYmZqbnJ2en6ChoqOkpaanqKmqq6ytrq+wsbKztLW2t7i5uru8vb6/wMHCw8TFxsfIycrLzM3Oz9DR0tPU1dbX2Nna29zd3t/g4eLj5OXm5+jp6uvs7e7v8PHy8/T19vf4+fr7/P3+/w==",
            ),
        ] {
            assert_eq!(encode_base64(bytes), expected);
            assert_eq!(decode_canonical_base64(expected).as_deref(), Some(bytes));
        }
    }

    #[test]
    fn base64_decoder_rejects_noncanonical_or_invalid_inputs() {
        for input in [
            "Zg",       // omitted padding
            "Zm8",      // omitted padding
            "Zg===",    // too much padding
            "=Zg=",     // padding before data
            "Z=g=",     // padding inside data
            "Zg=",      // incomplete quartet
            "Zg==AAAA", // padding before the final quartet
            "Zh==",     // Last data character has bits set where double padding requires zeroes
            "Zm9=",     // Last data character has bits set where single padding requires zeroes
            "Zg==\n",   // whitespace
            "Zg= ",     // whitespace replaces the second required padding character
            "Z g=",     // whitespace inside data
            "-_8=",     // URL-safe alphabet
            "Zg**",     // invalid alphabet characters
            "A",        // impossible encoded length
        ] {
            assert_eq!(decode_canonical_base64(input), None, "accepted {input:?}");
        }
    }

    #[test]
    fn pixel_centers_use_input_rect_without_scale_multiplication() {
        let center = map_pixel_center(transform(), 100, 50, 0u32, 0u32).unwrap();
        assert_eq!(center, PixelCenter::new(10.5, 20.5));
        let center = map_pixel_center(transform(), 100, 50, 99u32, 49u32).unwrap();
        assert_eq!(center, PixelCenter::new(109.5, 69.5));
    }

    #[test]
    fn fractional_ties_round_toward_positive_infinity() {
        let t = TransformInputs::from_values(0.0, 0.0, 1.0, 1.0, 1.0, 1.0);
        let center = map_pixel_center(t, 128, 128, 63u32, 63u32).unwrap();
        assert_eq!(center.x_css, 0.5);
        assert_eq!(center.y_css, 0.5);
        assert_eq!(round_css_pixel(-0.0078125).unwrap(), 0.0);
        assert_eq!(round_css_pixel(-0.0234375).unwrap(), -0.015625);
    }

    #[test]
    fn malformed_or_mismatched_png_is_cdp_failure() {
        let encoded = encode_base64(&png_1x1());
        assert!(validate_image_base64(&encoded, 1, 1).is_ok());
        assert_eq!(
            validate_image_base64(&encoded, 2, 1),
            Err(CoordinateError::CdpFailure)
        );
        let mut bytes = png_1x1();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        assert_eq!(
            validate_image_base64(&encode_base64(&bytes), 1, 1),
            Err(CoordinateError::CdpFailure)
        );
    }

    #[test]
    fn bracket_rejects_epoch_transform_and_event_changes() {
        let before = ViewportObservation::new(1, transform());
        let mut after = before;
        after.document_epoch = 2;
        assert_eq!(
            capture_screenshot(
                before,
                ScreenshotPayload::new(encode_base64(&png_1x1()), 1, 1),
                after,
                false
            ),
            Err(CoordinateError::invalid(
                InvalidCoordinatesReason::ConversionFailure
            ))
        );
        let after = before.with_invalidation_generation(1);
        assert!(capture_screenshot(
            before,
            ScreenshotPayload::new(encode_base64(&png_1x1()), 1, 1),
            after,
            false
        )
        .is_err());
    }

    #[test]
    fn store_invalidation_stales_without_removing_bytes() {
        let encoded = encode_base64(&png_1x1());
        let snapshot = ScreenshotSnapshot::new(
            "snap",
            1,
            "https://example.test",
            encoded,
            1,
            1,
            InputRect::new(0.0, 0.0, 1.0, 1.0),
            1.0,
            1.0,
        )
        .unwrap();
        let mut store = ScreenshotStore::new(1).unwrap();
        store.retain(snapshot).unwrap();
        store.invalidate_transform();
        let state = ViewportObservation::new(
            1,
            TransformInputs::from_values(0.0, 0.0, 1.0, 1.0, 1.0, 1.0),
        );
        assert_eq!(
            store.validate_for_click("snap", state),
            Err(StaleSnapshotReason::ViewportTransformChanged)
        );
        assert_eq!(store.len(), 1);
    }
}
