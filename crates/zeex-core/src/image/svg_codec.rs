use std::io::Read;
use std::path::Path;
use std::sync::{Arc, LazyLock};

use resvg::tiny_skia::{Pixmap, PremultipliedColorU8, Transform};
use resvg::usvg::{self, FontdbResolver, Group, ImageHrefResolver, Node, Options, Resolvers, Tree};
use usvg::fontdb::{Database, Family, Query};

use crate::contracts::ZeexError;
use crate::image::transform::compute_vector_preview_dimensions;
use crate::image::{
    MAX_SVG_ELEMENTS, MAX_SVG_FILTER_ELEMENTS, MAX_SVG_USE_ELEMENTS, MAX_SVG_XML_DEPTH,
    PreviewRequest, map_fs_error,
};

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

struct SystemFonts {
    resolver: FontdbResolver,
    default_family: String,
}

fn pick_available_family(db: &Database, candidates: &[&str], fallback: &str) -> String {
    for &candidate in candidates {
        let query = Query {
            families: &[Family::Name(candidate)],
            ..Query::default()
        };
        if db.query(&query).is_some() {
            return candidate.to_owned();
        }
    }
    fallback.to_owned()
}

fn configure_system_font_database() -> (Arc<Database>, String) {
    let mut db = Database::new();
    db.load_system_fonts();
    if db.is_empty() {
        let android_fonts = Path::new("/system/fonts");
        if android_fonts.is_dir() {
            db.load_fonts_dir(android_fonts);
        }
    }

    let first_loaded = db
        .faces()
        .find_map(|face| face.families.first().map(|(name, _)| name.clone()))
        .unwrap_or_else(|| String::from("sans-serif"));

    let sans = pick_available_family(
        &db,
        &[
            "Arial",
            "Roboto",
            "Droid Sans",
            "Noto Sans",
            "DejaVu Sans",
            "Liberation Sans",
            "Helvetica",
            "Segoe UI",
        ],
        &first_loaded,
    );
    let serif = pick_available_family(
        &db,
        &[
            "Times New Roman",
            "Noto Serif",
            "Droid Serif",
            "DejaVu Serif",
            "Liberation Serif",
            "Georgia",
        ],
        &sans,
    );
    let monospace = pick_available_family(
        &db,
        &[
            "Courier New",
            "Droid Sans Mono",
            "Roboto Mono",
            "Cutive Mono",
            "DejaVu Sans Mono",
            "Liberation Mono",
            "Consolas",
        ],
        &sans,
    );
    let cursive = pick_available_family(
        &db,
        &["Comic Sans MS", "Dancing Script", "Coming Soon"],
        &sans,
    );
    let fantasy = pick_available_family(&db, &["Impact", "Papyrus"], &sans);

    db.set_sans_serif_family(sans.clone());
    db.set_serif_family(serif);
    db.set_monospace_family(monospace);
    db.set_cursive_family(cursive);
    db.set_fantasy_family(fantasy);

    (Arc::new(db), sans)
}

static SYSTEM_FONTS: LazyLock<SystemFonts> = LazyLock::new(|| {
    let (db, default_family) = configure_system_font_database();
    SystemFonts {
        resolver: FontdbResolver::new(move || db),
        default_family,
    }
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SvgHeaderInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
}

fn svg_error(reported_path: &str, detail: impl Into<String>) -> ZeexError {
    ZeexError::InvalidImageData {
        path: reported_path.to_owned(),
        reason: detail.into(),
    }
}

fn svg_memory_error(reported_path: &str, required_bytes: u64, limit_bytes: u64) -> ZeexError {
    ZeexError::ImageMemoryLimitExceeded {
        path: reported_path.to_owned(),
        required_bytes,
        limit_bytes,
    }
}

pub(crate) fn validate_svg_prefix(magic: &[u8], reported_path: &str) -> Result<(), ZeexError> {
    if magic.is_empty() || magic.contains(&0) {
        return Err(svg_error(
            reported_path,
            "file content does not match SVG text document",
        ));
    }
    let stripped = magic.strip_prefix(&UTF8_BOM).unwrap_or(magic);
    let trimmed_start = stripped
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(stripped.len());
    let rest = stripped.get(trimmed_start..).unwrap_or(&[]);
    if !rest.starts_with(b"<") {
        return Err(svg_error(
            reported_path,
            "file content does not start with an XML or SVG tag",
        ));
    }
    Ok(())
}

pub(crate) fn is_svg_signature(magic: &[u8]) -> bool {
    if magic.is_empty() || magic.contains(&0) {
        return false;
    }
    let stripped = magic.strip_prefix(&UTF8_BOM).unwrap_or(magic);
    let trimmed_start = stripped
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(stripped.len());
    let rest = stripped.get(trimmed_start..).unwrap_or(&[]);
    if rest
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"<svg"))
    {
        return rest
            .get(4)
            .is_none_or(|&b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/' | b':'));
    }
    if rest
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"<?xml"))
    {
        return rest
            .get(5)
            .is_none_or(|&b| b.is_ascii_whitespace() || b == b'?');
    }
    false
}

fn read_bounded_svg_bytes<R: Read>(
    source: R,
    reported_path: &str,
    max_svg_file_bytes: u64,
) -> Result<Vec<u8>, ZeexError> {
    let mut bytes = Vec::new();
    let cap = max_svg_file_bytes.saturating_add(1);
    source
        .take(cap)
        .read_to_end(&mut bytes)
        .map_err(|error| map_fs_error(reported_path, &error))?;
    let actual_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if actual_len > max_svg_file_bytes {
        return Err(svg_memory_error(
            reported_path,
            actual_len,
            max_svg_file_bytes,
        ));
    }
    Ok(bytes)
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn local_tag_name(raw_name: &[u8]) -> &[u8] {
    match raw_name.iter().rposition(|&b| b == b':') {
        Some(pos) => raw_name.get(pos + 1..).unwrap_or(raw_name),
        None => raw_name,
    }
}

fn find_tag_close(bytes: &[u8], start: usize) -> Option<usize> {
    let mut idx = start;
    let mut quote: Option<u8> = None;
    while idx < bytes.len() {
        let byte = *bytes.get(idx)?;
        match quote {
            Some(q) if byte == q => quote = None,
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(idx),
            Some(_) | None => {}
        }
        idx += 1;
    }
    None
}

struct SvgScanCounters {
    depth: u32,
    elements: usize,
    use_elements: usize,
    filter_elements: usize,
    saw_root_svg: bool,
}

fn process_svg_tag(
    inside: &[u8],
    counters: &mut SvgScanCounters,
    reported_path: &str,
) -> Result<(), ZeexError> {
    if inside.starts_with(b"/") {
        counters.depth = counters.depth.saturating_sub(1);
        return Ok(());
    }
    if inside.starts_with(b"!") {
        return Err(svg_error(
            reported_path,
            "unsupported XML declaration inside SVG",
        ));
    }

    let self_closing = inside.ends_with(b"/");
    let name_end = inside
        .iter()
        .position(|&b| b.is_ascii_whitespace() || b == b'/')
        .unwrap_or(inside.len());
    let raw_name = inside.get(..name_end).unwrap_or(&[]);
    let name = local_tag_name(raw_name);
    if name.is_empty() {
        return Err(svg_error(reported_path, "malformed XML tag name in SVG"));
    }

    if counters.elements == 0 {
        if !name.eq_ignore_ascii_case(b"svg") {
            return Err(svg_error(reported_path, "XML root element is not <svg>"));
        }
        counters.saw_root_svg = true;
    }

    counters.elements += 1;
    if counters.elements > MAX_SVG_ELEMENTS {
        return Err(svg_error(
            reported_path,
            "SVG element count exceeds complexity limit",
        ));
    }
    if name.eq_ignore_ascii_case(b"use") {
        counters.use_elements += 1;
        if counters.use_elements > MAX_SVG_USE_ELEMENTS {
            return Err(svg_error(
                reported_path,
                "SVG <use> reference count exceeds complexity limit",
            ));
        }
    }
    if name.eq_ignore_ascii_case(b"filter")
        || name.get(..2).is_some_and(|p| p.eq_ignore_ascii_case(b"fe"))
    {
        counters.filter_elements += 1;
        if counters.filter_elements > MAX_SVG_FILTER_ELEMENTS {
            return Err(svg_error(
                reported_path,
                "SVG filter primitive count exceeds complexity limit",
            ));
        }
    }

    if !self_closing {
        counters.depth = counters.depth.saturating_add(1);
        if counters.depth > MAX_SVG_XML_DEPTH {
            return Err(svg_error(
                reported_path,
                "SVG XML nesting depth exceeds complexity limit",
            ));
        }
    }
    Ok(())
}

fn scan_svg_structure(text: &str, reported_path: &str) -> Result<(), ZeexError> {
    let bytes = text.as_bytes();
    if bytes.contains(&0) {
        return Err(svg_error(reported_path, "SVG contains NUL byte"));
    }
    for forbidden in [
        b"<!doctype".as_slice(),
        b"<!entity".as_slice(),
        b"<!element".as_slice(),
        b"<!attlist".as_slice(),
    ] {
        if contains_ascii_case_insensitive(bytes, forbidden) {
            return Err(svg_error(
                reported_path,
                "SVG DTD and entity declarations are prohibited",
            ));
        }
    }

    let mut idx = 0_usize;
    let mut counters = SvgScanCounters {
        depth: 0,
        elements: 0,
        use_elements: 0,
        filter_elements: 0,
        saw_root_svg: false,
    };

    while idx < bytes.len() {
        let Some(rel_lt) = bytes
            .get(idx..)
            .and_then(|s| s.iter().position(|&b| b == b'<'))
        else {
            break;
        };
        idx += rel_lt;
        let rest = bytes.get(idx..).unwrap_or(&[]);

        if rest.starts_with(b"<!--") {
            let Some(end_rel) = rest.windows(3).position(|w| w == b"-->") else {
                return Err(svg_error(reported_path, "unterminated XML comment in SVG"));
            };
            idx += end_rel + 3;
            continue;
        }
        if rest.starts_with(b"<![CDATA[") {
            let Some(end_rel) = rest.windows(3).position(|w| w == b"]]>") else {
                return Err(svg_error(
                    reported_path,
                    "unterminated CDATA section in SVG",
                ));
            };
            idx += end_rel + 3;
            continue;
        }
        if rest.starts_with(b"<?") {
            let Some(end_rel) = rest.windows(2).position(|w| w == b"?>") else {
                return Err(svg_error(
                    reported_path,
                    "unterminated XML processing instruction in SVG",
                ));
            };
            idx += end_rel + 2;
            continue;
        }

        let Some(close_pos) = find_tag_close(bytes, idx + 1) else {
            return Err(svg_error(reported_path, "unterminated XML tag in SVG"));
        };
        let inside = bytes.get(idx + 1..close_pos).unwrap_or(&[]);
        process_svg_tag(inside, &mut counters, reported_path)?;
        idx = close_pos + 1;
    }

    if !counters.saw_root_svg {
        return Err(svg_error(reported_path, "missing <svg> root element"));
    }

    Ok(())
}

fn count_expanded_nodes(group: &Group, count: &mut usize, limit: usize) -> bool {
    for child in group.children() {
        *count += 1;
        if *count > limit {
            return false;
        }
        if let Node::Group(nested) = child
            && !count_expanded_nodes(nested, count, limit)
        {
            return false;
        }
    }
    true
}

fn parse_safe_svg_tree(
    bytes: &[u8],
    reported_path: &str,
    load_fonts: bool,
) -> Result<Tree, ZeexError> {
    let stripped = bytes.strip_prefix(&UTF8_BOM).unwrap_or(bytes);
    let text = std::str::from_utf8(stripped)
        .map_err(|_| svg_error(reported_path, "SVG file is not valid UTF-8"))?;
    scan_svg_structure(text, reported_path)?;

    let default_family = if load_fonts {
        SYSTEM_FONTS.default_family.clone()
    } else {
        String::from("sans-serif")
    };
    let options = Options {
        resources_dir: None,
        max_depth: MAX_SVG_XML_DEPTH,
        font_family: default_family,
        ..Options::default()
    };
    let resolve_data =
        Box::new(|_: &str, _: std::sync::Arc<Vec<u8>>, _: &Options, _: &Resolvers<'_>| None);
    let resolve_string = Box::new(|_: &str, _: &Options, _: &Resolvers<'_>| None);
    let mut resolvers = Resolvers {
        image_href: ImageHrefResolver {
            resolve_data,
            resolve_string,
        },
        ..Resolvers::default()
    };
    if load_fonts {
        resolvers.font = &SYSTEM_FONTS.resolver;
    }

    let tree = Tree::from_str(text, &options, &resolvers)
        .map_err(|error| svg_error(reported_path, format!("invalid SVG document: {error}")))?;

    let mut expanded_nodes = 0_usize;
    if !count_expanded_nodes(tree.root(), &mut expanded_nodes, MAX_SVG_ELEMENTS) {
        return Err(svg_error(
            reported_path,
            "expanded SVG scene graph exceeds complexity limit",
        ));
    }

    Ok(tree)
}

fn safe_svg_dimension(raw: f32) -> u32 {
    if !raw.is_finite() || raw <= 0.0 {
        return 1;
    }
    let clamped = raw.ceil().clamp(1.0, f32::from(u16::MAX));
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        clamped as u32
    }
}

pub(crate) fn inspect_svg_header<R: Read>(
    source: R,
    reported_path: &str,
    max_svg_file_bytes: u64,
) -> Result<SvgHeaderInfo, ZeexError> {
    let bytes = read_bounded_svg_bytes(source, reported_path, max_svg_file_bytes)?;
    let tree = parse_safe_svg_tree(&bytes, reported_path, false)?;
    let size = tree.size();
    Ok(SvgHeaderInfo {
        width: safe_svg_dimension(size.width()),
        height: safe_svg_dimension(size.height()),
    })
}

pub(crate) fn decode_svg_preview<R: Read>(
    source: R,
    reported_path: &str,
    request: PreviewRequest,
    max_rgba_bytes: usize,
    max_svg_file_bytes: u64,
) -> Result<(u32, u32, u32, u32, Vec<u8>), ZeexError> {
    let bytes = read_bounded_svg_bytes(source, reported_path, max_svg_file_bytes)?;
    let tree = parse_safe_svg_tree(&bytes, reported_path, true)?;
    let size = tree.size();
    let src_w = safe_svg_dimension(size.width());
    let src_h = safe_svg_dimension(size.height());

    let (target_w, target_h) =
        compute_vector_preview_dimensions(src_w, src_h, request, max_rgba_bytes)?;

    let required_bytes = u64::from(target_w)
        .saturating_mul(u64::from(target_h))
        .saturating_mul(4);
    let limit_u64 = u64::try_from(max_rgba_bytes).unwrap_or(u64::MAX);
    if required_bytes > limit_u64 {
        return Err(svg_memory_error(reported_path, required_bytes, limit_u64));
    }

    let mut pixmap = Pixmap::new(target_w, target_h)
        .ok_or_else(|| svg_memory_error(reported_path, required_bytes, limit_u64))?;

    #[allow(clippy::cast_precision_loss)]
    let scale_x = (target_w as f32) / size.width().max(1.0);
    #[allow(clippy::cast_precision_loss)]
    let scale_y = (target_h as f32) / size.height().max(1.0);
    let transform = Transform::from_scale(scale_x, scale_y);

    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let mut rgba = Vec::with_capacity(pixmap.data().len());
    for &[r, g, b, a] in pixmap.data().as_chunks::<4>().0 {
        if let Some(premul) = PremultipliedColorU8::from_rgba(r, g, b, a) {
            let straight = premul.demultiply();
            rgba.extend_from_slice(&[
                straight.red(),
                straight.green(),
                straight.blue(),
                straight.alpha(),
            ]);
        } else {
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }

    Ok((target_w, target_h, src_w, src_h, rgba))
}
