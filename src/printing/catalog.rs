//! Built-in Brother DK rolls that fit the QL-800 at 300 dpi.
//!
//! Dot figures follow the QL-800/810W/820NWB raster command reference
//! (section 2.3). Width is the side across the print head. Detection maps
//! media width/length/type to a size, not to a DK product code.

use serde::Serialize;

pub const QL800_MAX_WIDTH_MM: f64 = 62.0;
pub const CONTINUOUS_MIN_MM: f64 = 12.7;
pub const CONTINUOUS_MAX_MM: f64 = 1000.0;
pub const CONTINUOUS_FEED_DOTS: i32 = 35;
pub const QL800_VENDOR: &str = "04f9";
/// Documented in the QL-800 raster guide appendix. Confirm on hardware.
#[allow(dead_code)]
pub const QL800_PRODUCT: &str = "209b";

#[derive(Clone, Debug, Serialize)]
pub struct BuiltinSize {
    pub id: &'static str,
    pub name: &'static str,
    pub dk_code: Option<&'static str>,
    pub kind: &'static str,
    pub width_mm: f64,
    pub length_mm: Option<f64>,
    pub default_length_mm: Option<f64>,
    pub dots_total_w: i32,
    pub dots_total_l: i32,
    pub printable_w: i32,
    pub printable_l: i32,
    pub margin_top: i32,
    pub margin_bottom: i32,
    pub margin_left: i32,
    pub margin_right: i32,
    pub color: &'static str,
    pub verified: bool,
    pub notes: Option<&'static str>,
}

const fn die(
    id: &'static str,
    name: &'static str,
    dk: Option<&'static str>,
    kind: &'static str,
    width_mm: f64,
    length_mm: f64,
    tw: i32,
    tl: i32,
    pw: i32,
    pl: i32,
    verified: bool,
    notes: Option<&'static str>,
) -> BuiltinSize {
    BuiltinSize {
        id,
        name,
        dk_code: dk,
        kind,
        width_mm,
        length_mm: Some(length_mm),
        default_length_mm: None,
        dots_total_w: tw,
        dots_total_l: tl,
        printable_w: pw,
        printable_l: pl,
        margin_top: if tl > pl { (tl - pl) / 2 } else { 0 },
        margin_bottom: if tl > pl { tl - pl - (tl - pl) / 2 } else { 0 },
        margin_left: if tw > pw { (tw - pw) / 2 } else { 0 },
        margin_right: if tw > pw { tw - pw - (tw - pw) / 2 } else { 0 },
        color: "black",
        verified,
        notes,
    }
}

const fn endless(
    id: &'static str,
    name: &'static str,
    dk: Option<&'static str>,
    width_mm: f64,
    tw: i32,
    pw: i32,
    verified: bool,
    notes: Option<&'static str>,
    color: &'static str,
) -> BuiltinSize {
    BuiltinSize {
        id,
        name,
        dk_code: dk,
        kind: "continuous",
        width_mm,
        length_mm: None,
        default_length_mm: Some(90.0),
        dots_total_w: tw,
        dots_total_l: 0,
        printable_w: pw,
        printable_l: 0,
        margin_top: CONTINUOUS_FEED_DOTS,
        margin_bottom: CONTINUOUS_FEED_DOTS,
        margin_left: if tw > pw { (tw - pw) / 2 } else { 0 },
        margin_right: if tw > pw { tw - pw - (tw - pw) / 2 } else { 0 },
        color,
        verified,
        notes,
    }
}

pub const BUILTIN_SIZES: &[BuiltinSize] = &[
    die("dk-1201", "Standard address", Some("DK-1201"), "die_cut", 29.0, 90.3, 342, 1061, 306, 991, true, None),
    die("dk-1209", "Small address", Some("DK-1209"), "die_cut", 29.0, 62.0, 342, 732, 306, 662, false, Some("UNVERIFIED: DK-1209 is not in the QL-800 raster size table. Dot figures are estimated from 29 mm width until tested on hardware.")),
    die("dk-1208", "Large address", Some("DK-1208"), "die_cut", 38.0, 90.3, 449, 1061, 413, 991, true, None),
    die("dk-1202", "Shipping", Some("DK-1202"), "die_cut", 62.0, 100.0, 732, 1179, 696, 1109, true, None),
    die("dk-1204", "Multi-purpose", Some("DK-1204"), "die_cut", 17.0, 54.3, 201, 636, 165, 566, true, None),
    die("dk-1203", "File folder", Some("DK-1203"), "die_cut", 17.0, 87.1, 201, 1026, 165, 956, true, None),
    die("dk-1221", "Square", Some("DK-1221"), "die_cut", 23.0, 23.0, 272, 272, 236, 202, true, None),
    die("dk-1218", "Round 24 mm", Some("DK-1218"), "round", 24.0, 24.0, 284, 284, 236, 236, true, None),
    die("dk-1219", "Round 12 mm", Some("DK-1219"), "round", 12.0, 12.0, 142, 142, 94, 94, true, None),
    die("dk-1207", "CD/DVD", Some("DK-1207"), "round", 58.0, 58.0, 688, 688, 618, 618, true, None),
    die("die-29x42", "29 x 42 mm die-cut", None, "die_cut", 29.0, 42.0, 342, 495, 306, 425, true, Some("Dots verified in the raster guide; DK product code unknown.")),
    die("die-39x48", "39 x 48 mm die-cut", None, "die_cut", 39.0, 48.0, 461, 565, 425, 495, true, Some("Dots verified in the raster guide; DK product code unknown.")),
    die("die-52x29", "52 x 29 mm die-cut", None, "die_cut", 52.0, 29.0, 614, 341, 578, 271, true, Some("Dots verified in the raster guide; DK product code unknown.")),
    die("die-54x29", "54 x 29 mm die-cut", None, "die_cut", 54.0, 29.0, 638, 341, 602, 271, true, Some("Dots verified in the raster guide; DK product code unknown.")),
    die("die-60x86", "60 x 86 mm die-cut", None, "die_cut", 60.0, 86.0, 708, 1024, 672, 954, true, Some("Dots verified in the raster guide; DK product code unknown.")),
    die("die-62x29", "62 x 29 mm die-cut", None, "die_cut", 62.0, 29.0, 732, 341, 696, 271, true, Some("Dots verified in the raster guide; DK product code unknown.")),
    die("die-62x60", "62 x 60 mm die-cut", None, "die_cut", 62.0, 60.0, 732, 716, 696, 645, true, Some("Dots verified in the raster guide; DK product code unknown.")),
    die("die-62x75", "62 x 75 mm die-cut", None, "die_cut", 62.0, 75.0, 732, 891, 696, 820, true, Some("Dots verified in the raster guide; DK product code unknown.")),
    endless("dk-2214", "Continuous 12 mm", Some("DK-2214"), 12.0, 142, 106, true, None, "black"),
    endless("dk-2210", "Continuous 29 mm", Some("DK-2210"), 29.0, 342, 306, true, None, "black"),
    endless("dk-2211", "Continuous film 29 mm", Some("DK-2211"), 29.0, 342, 306, true, Some("Same dots as 29 mm paper; film vs paper cannot be detected."), "black"),
    endless("dk-2225", "Continuous 38 mm", Some("DK-2225"), 38.0, 449, 413, true, None, "black"),
    endless("dk-2223", "Continuous 50 mm", Some("DK-2223"), 50.0, 590, 554, true, None, "black"),
    endless("cont-54", "Continuous 54 mm", None, 54.0, 636, 590, true, Some("Dots verified; DK product code unknown."), "black"),
    endless("dk-2205", "Continuous 62 mm", Some("DK-2205"), 62.0, 732, 696, true, None, "black"),
    endless("dk-2212", "Continuous film 62 mm", Some("DK-2212"), 62.0, 732, 696, true, Some("Same dots as 62 mm paper."), "black"),
    endless("dk-2113", "Continuous clear film 62 mm", Some("DK-2113"), 62.0, 732, 696, false, Some("UNVERIFIED: sources disagree on DK-2113 width (62 or 29 mm). Detection reports width, so printing still works."), "black"),
    endless("dk-2251", "Continuous black/red 62 mm", Some("DK-2251"), 62.0, 732, 696, true, Some("Red/black printing is deferred; this roll prints black only for now."), "black_red"),
];

pub fn builtin_by_id(id: &str) -> Option<&'static BuiltinSize> {
    BUILTIN_SIZES.iter().find(|size| size.id == id)
}

/// Whether this paper can print more than black on the current QL path.
///
/// Catalog `color` is the paper capability (`black`, `black_red`, …).
/// Unknown or missing values are treated as unsupported. `black_red`
/// (DK-2251) is catalogued, but two-color raster is deferred, so the
/// printer still emits 1-bit black. The QL-800 itself is otherwise a
/// monochrome printer.
pub fn prints_color(paper_color: &str) -> bool {
    match paper_color.trim().to_ascii_lowercase().as_str() {
        "color" | "rgb" | "full" => true,
        _ => false,
    }
}

/// Map a QL status media report to a catalog size. Continuous length is 0.
pub fn match_detected(width_mm: i32, length_mm: i32, media_type: &str) -> Option<&'static BuiltinSize> {
    let continuous = media_type.eq_ignore_ascii_case("continuous") || media_type == "4A" || media_type == "4a" || length_mm == 0 && media_type != "die_cut" && media_type != "4B" && media_type != "4b";
    if continuous || length_mm == 0 {
        return BUILTIN_SIZES.iter().find(|size| {
            size.kind == "continuous" && (size.width_mm as i32) == width_mm
        });
    }
    BUILTIN_SIZES.iter().find(|size| {
        size.kind != "continuous"
            && (size.width_mm.round() as i32) == width_mm
            && size.length_mm.map(|len| len.round() as i32) == Some(length_mm)
    }).or_else(|| {
        // DK-1201 reports 29 x 90, not 90.3.
        BUILTIN_SIZES.iter().find(|size| {
            size.kind != "continuous"
                && (size.width_mm.round() as i32) == width_mm
                && size.length_mm.map(|len| (len - length_mm as f64).abs() < 1.0).unwrap_or(false)
        })
    })
}

pub fn validate_custom(
    kind: &str,
    width_mm: f64,
    length_mm: Option<f64>,
    default_length_mm: Option<f64>,
    printable_w: i32,
    printable_l: i32,
    dots_total_w: i32,
    dots_total_l: i32,
    margins: (i32, i32, i32, i32),
) -> Result<(), String> {
    if !matches!(kind, "die_cut" | "continuous" | "round") {
        return Err("kind must be die_cut, continuous, or round".into());
    }
    if !(width_mm > 0.0 && width_mm <= QL800_MAX_WIDTH_MM) {
        return Err("width must be greater than 0 and at most 62 mm for the QL-800".into());
    }
    if kind == "continuous" {
        let len = default_length_mm.or(length_mm).unwrap_or(0.0);
        if !(CONTINUOUS_MIN_MM..=CONTINUOUS_MAX_MM).contains(&len) {
            return Err("continuous length must be between 12.7 mm and 1000 mm".into());
        }
    } else if length_mm.unwrap_or(0.0) <= 0.0 {
        return Err("die-cut and round sizes need a length".into());
    }
    if printable_w <= 0 || printable_l <= 0 || dots_total_w <= 0 {
        return Err("printable area and total dots must be positive".into());
    }
    if printable_w > dots_total_w {
        return Err("printable width must fit inside the label".into());
    }
    if kind != "continuous" && (dots_total_l <= 0 || printable_l > dots_total_l) {
        return Err("printable length must fit inside the label".into());
    }
    let (top, bottom, left, right) = margins;
    if [top, bottom, left, right].iter().any(|v| *v < 0) {
        return Err("margins cannot be negative".into());
    }
    if left + printable_w + right > dots_total_w + 2 {
        return Err("left/right margins must stay inside the label".into());
    }
    if kind != "continuous" && top + printable_l + bottom > dots_total_l + 2 {
        return Err("top/bottom margins must stay inside the label".into());
    }
    Ok(())
}

pub fn mm_to_dots(mm: f64) -> i32 {
    (mm * 300.0 / 25.4).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dk1201_matches_guide_dots() {
        let size = builtin_by_id("dk-1201").unwrap();
        assert_eq!((size.dots_total_w, size.dots_total_l), (342, 1061));
        assert_eq!((size.printable_w, size.printable_l), (306, 991));
        assert!(size.verified);
    }

    #[test]
    fn unverified_sizes_are_flagged() {
        assert!(!builtin_by_id("dk-1209").unwrap().verified);
        assert!(!builtin_by_id("dk-2113").unwrap().verified);
    }

    #[test]
    fn detect_dk1201_from_status() {
        let size = match_detected(29, 90, "die_cut").unwrap();
        assert_eq!(size.id, "dk-1201");
        let cont = match_detected(62, 0, "continuous").unwrap();
        assert_eq!(cont.kind, "continuous");
        assert_eq!(cont.width_mm, 62.0);
    }

    #[test]
    fn custom_width_cannot_exceed_ql800() {
        let err = validate_custom("die_cut", 102.0, Some(51.0), None, 100, 100, 120, 120, (0, 0, 0, 0)).unwrap_err();
        assert!(err.contains("62 mm"));
    }

    #[test]
    fn catalog_covers_ql800_diecut_continuous_round() {
        assert!(BUILTIN_SIZES.iter().any(|s| s.kind == "die_cut"));
        assert!(BUILTIN_SIZES.iter().any(|s| s.kind == "continuous"));
        assert!(BUILTIN_SIZES.iter().any(|s| s.kind == "round"));
        assert!(BUILTIN_SIZES.iter().all(|s| s.width_mm <= 62.0));
    }

    #[test]
    fn unknown_and_deferred_paper_colors_are_monochrome() {
        assert!(!prints_color(""));
        assert!(!prints_color("black"));
        assert!(!prints_color("black_red"));
        assert!(!prints_color("mystery"));
        assert_eq!(builtin_by_id("dk-1201").unwrap().color, "black");
        assert_eq!(builtin_by_id("dk-2251").unwrap().color, "black_red");
        assert!(!prints_color(builtin_by_id("dk-1201").unwrap().color));
        assert!(!prints_color(builtin_by_id("dk-2251").unwrap().color));
    }
}
