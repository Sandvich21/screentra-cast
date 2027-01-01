//! Shared 2D/3D code element: symbology validation, contrast, conversion, and render.
//!
//! Server encode uses `rxing` (Apache-2.0) except default QR and Code 128, which keep
//! the previous `qrcode` / Code 128 drawers so converted labels stay raster-identical.
//! Decode self-checks in tests also use `rxing`.

use image::GenericImageView;
use qrcode::{EcLevel, QrCode};
use rxing::{
    common::HybridBinarizer, BarcodeFormat, BinaryBitmap, DecodeHints, EncodeHints, Luma8Source,
    MultiFormatReader, MultiFormatWriter, Reader, Writer,
};
use serde_json::{json, Map, Value};

pub const WIRE: &str = "code";
pub const MIN_CONTRAST: f64 = 4.0;
pub const LOGO_MAX_FRACTION: f64 = 0.22;

const CODE128: [&str; 107] = [
    "11011001100", "11001101100", "11001100110", "10010011000", "10010001100", "10001001100",
    "10011001000", "10011000100", "10001100100", "11001001000", "11001000100", "11000100100",
    "10110011100", "10011011100", "10011001110", "10111001100", "10011101100", "10011100110",
    "11001110010", "11001011100", "11001001110", "11011100100", "11001110100", "11101101110",
    "11101001100", "11100101100", "11100100110", "11101100100", "11100110100", "11100110010",
    "11011011000", "11011000110", "11000110110", "10100011000", "10001011000", "10001000110",
    "10110001000", "10001101000", "10001100010", "11010001000", "11000101000", "11000100010",
    "10110111000", "10110001110", "10001101110", "10111011000", "10111000110", "10001110110",
    "11101110110", "11010001110", "11000101110", "11011101000", "11011100010", "11011101110",
    "11101011000", "11101000110", "11100010110", "11101101000", "11101100010", "11100011010",
    "11101111010", "11001000010", "11110001010", "10100110000", "10100001100", "10010110000",
    "10010000110", "10000101100", "10000100110", "10110010000", "10110000100", "10011010000",
    "10011000010", "10000110100", "10000110010", "11000010010", "11001010000", "11110111010",
    "11000010100", "10001111010", "10100111100", "10010111100", "10010011110", "10111100100",
    "10011110100", "10011110010", "11110100100", "11110010100", "11110010010", "11011011110",
    "11011110110", "11110110110", "10101111000", "10100011110", "10001011110", "10111101000",
    "10111100010", "11110101000", "11110100010", "10111011110", "10111101110", "11101011110",
    "11110101110", "11010000100", "11010010000", "11010011100", "11000111010",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Symbology {
    Qr,
    MicroQr,
    DataMatrix,
    Aztec,
    Pdf417,
    Code128,
    Code39,
    Ean13,
    UpcA,
    Itf14,
}

impl Symbology {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "qr" | "qrcode" | "qr_code" => Some(Self::Qr),
            "microqr" | "micro_qr" | "micro-qr" => Some(Self::MicroQr),
            "datamatrix" | "data_matrix" | "data-matrix" => Some(Self::DataMatrix),
            "aztec" => Some(Self::Aztec),
            "pdf417" | "pdf_417" => Some(Self::Pdf417),
            "code128" | "code_128" | "code-128" => Some(Self::Code128),
            "code39" | "code_39" | "code-39" => Some(Self::Code39),
            "ean13" | "ean_13" | "ean-13" => Some(Self::Ean13),
            "upca" | "upc_a" | "upc-a" => Some(Self::UpcA),
            "itf14" | "itf_14" | "itf-14" | "itf" => Some(Self::Itf14),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Qr => "qr",
            Self::MicroQr => "microqr",
            Self::DataMatrix => "datamatrix",
            Self::Aztec => "aztec",
            Self::Pdf417 => "pdf417",
            Self::Code128 => "code128",
            Self::Code39 => "code39",
            Self::Ean13 => "ean13",
            Self::UpcA => "upca",
            Self::Itf14 => "itf14",
        }
    }

    pub fn is_1d(self) -> bool {
        matches!(self, Self::Code128 | Self::Code39 | Self::Ean13 | Self::UpcA | Self::Itf14)
    }

    pub fn allows_logo(self) -> bool {
        matches!(self, Self::Qr | Self::Aztec | Self::DataMatrix)
    }

    fn rxing_format(self) -> BarcodeFormat {
        match self {
            Self::Qr => BarcodeFormat::QR_CODE,
            Self::MicroQr => BarcodeFormat::MICRO_QR_CODE,
            Self::DataMatrix => BarcodeFormat::DATA_MATRIX,
            Self::Aztec => BarcodeFormat::AZTEC,
            Self::Pdf417 => BarcodeFormat::PDF_417,
            Self::Code128 => BarcodeFormat::CODE_128,
            Self::Code39 => BarcodeFormat::CODE_39,
            Self::Ean13 => BarcodeFormat::EAN_13,
            Self::UpcA => BarcodeFormat::UPC_A,
            Self::Itf14 => BarcodeFormat::ITF,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CodeProps {
    pub symbology: Symbology,
    pub fg: String,
    pub bg: String,
    pub transparent_bg: bool,
    pub ecc: String,
    pub quiet_zone: bool,
    pub quiet_zone_size: i32,
    pub logo_url: String,
    pub logo_size: f64,
}

pub fn is_code_type(widget_type: &str) -> bool {
    matches!(
        widget_type,
        "code" | "qr" | "barcode" | "qrcode" | "qr_code" | "code128" | "code-128"
    )
}

pub fn symbology_for_legacy(widget_type: &str, props: &Value) -> Symbology {
    if let Some(raw) = props.get("symbology").and_then(Value::as_str) {
        if let Some(sym) = Symbology::parse(raw) {
            return sym;
        }
    }
    match widget_type {
        "barcode" | "code128" | "code-128" => Symbology::Code128,
        _ => Symbology::Qr,
    }
}

pub fn props_from_value(widget_type: &str, props: &Value) -> CodeProps {
    let symbology = symbology_for_legacy(widget_type, props);
    let fg = props
        .get("color")
        .or_else(|| props.get("fg"))
        .and_then(Value::as_str)
        .unwrap_or("#000000")
        .to_string();
    let bg = props
        .get("background")
        .or_else(|| props.get("bg"))
        .and_then(Value::as_str)
        .unwrap_or("#ffffff")
        .to_string();
    let transparent_bg = props.get("transparent_bg").and_then(Value::as_bool).unwrap_or(false);
    let mut ecc = props
        .get("ecc")
        .and_then(Value::as_str)
        .unwrap_or("M")
        .to_ascii_uppercase();
    let logo_url = props
        .get("logo_url")
        .or_else(|| props.get("logo"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !logo_url.is_empty() && symbology == Symbology::Qr {
        ecc = "H".into();
    }
    CodeProps {
        symbology,
        fg,
        bg,
        transparent_bg,
        ecc,
        quiet_zone: props.get("quiet_zone").and_then(Value::as_bool).unwrap_or(true),
        quiet_zone_size: props
            .get("quiet_zone_size")
            .and_then(Value::as_i64)
            .unwrap_or(4)
            .clamp(0, 16) as i32,
        logo_url,
        logo_size: props
            .get("logo_size")
            .and_then(Value::as_f64)
            .unwrap_or(0.18)
            .clamp(0.08, LOGO_MAX_FRACTION),
    }
}

pub fn parse_hex_color(raw: &str) -> Option<(u8, u8, u8)> {
    let s = raw.trim().trim_start_matches('#');
    if s.len() == 3 {
        let r = u8::from_str_radix(&s[0..1].repeat(2), 16).ok()?;
        let g = u8::from_str_radix(&s[1..2].repeat(2), 16).ok()?;
        let b = u8::from_str_radix(&s[2..3].repeat(2), 16).ok()?;
        return Some((r, g, b));
    }
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r, g, b))
}

fn channel_lin(c: u8) -> f64 {
    let s = f64::from(c) / 255.0;
    if s <= 0.03928 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

pub fn relative_luminance(rgb: (u8, u8, u8)) -> f64 {
    0.2126 * channel_lin(rgb.0) + 0.7152 * channel_lin(rgb.1) + 0.0722 * channel_lin(rgb.2)
}

pub fn contrast_ratio(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let l1 = relative_luminance(a);
    let l2 = relative_luminance(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

pub fn to_gray(rgb: (u8, u8, u8)) -> (u8, u8, u8) {
    let y = ((u16::from(rgb.0) * 30 + u16::from(rgb.1) * 59 + u16::from(rgb.2) * 11) / 100) as u8;
    (y, y, y)
}

pub fn inverted_qr_warning(props: &CodeProps) -> bool {
    if props.symbology != Symbology::Qr && props.symbology != Symbology::MicroQr {
        return false;
    }
    let Some(fg) = parse_hex_color(&props.fg) else { return false };
    let bg = if props.transparent_bg {
        (255, 255, 255)
    } else {
        parse_hex_color(&props.bg).unwrap_or((255, 255, 255))
    };
    relative_luminance(fg) > relative_luminance(bg)
}

fn gs1_check_digit(digits: &str) -> Option<u8> {
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut sum = 0u32;
    for (i, ch) in digits.chars().rev().enumerate() {
        let n = ch.to_digit(10)?;
        sum += if i % 2 == 0 { n * 3 } else { n };
    }
    Some(((10 - (sum % 10)) % 10) as u8)
}

fn normalize_gs1(payload: &str, body_len: usize) -> Result<String, String> {
    let digits: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    if !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err("EAN/UPC/ITF codes accept digits only".into());
    }
    if digits.len() == body_len {
        let check = gs1_check_digit(&digits).ok_or("Could not compute the check digit")?;
        return Ok(format!("{digits}{check}"));
    }
    if digits.len() == body_len + 1 {
        let body = &digits[..body_len];
        let given = digits.as_bytes()[body_len] - b'0';
        let expect = gs1_check_digit(body).ok_or("Could not compute the check digit")?;
        if given != expect {
            return Err(format!("Check digit should be {expect}"));
        }
        return Ok(digits);
    }
    Err(format!("Need {body_len} digits, or {} digits with a check digit", body_len + 1))
}

pub fn validate_payload(symbology: Symbology, payload: &str) -> Result<String, String> {
    let text = payload.trim();
    if text.is_empty() {
        return Err("Enter a value to encode".into());
    }
    match symbology {
        Symbology::Qr => {
            if text.len() > 1200 {
                return Err("QR payload is too long".into());
            }
            Ok(text.to_string())
        }
        Symbology::MicroQr => {
            if text.len() > 35 {
                return Err("Micro QR holds at most 35 characters".into());
            }
            Ok(text.to_string())
        }
        Symbology::DataMatrix => {
            if text.len() > 1556 {
                return Err("Data Matrix payload is too long".into());
            }
            Ok(text.to_string())
        }
        Symbology::Aztec => {
            if text.len() > 1800 {
                return Err("Aztec payload is too long".into());
            }
            Ok(text.to_string())
        }
        Symbology::Pdf417 => {
            if text.len() > 1100 {
                return Err("PDF417 payload is too long".into());
            }
            Ok(text.to_string())
        }
        Symbology::Code128 => {
            if text.len() > 80 {
                return Err("Code 128 payload is too long".into());
            }
            if !text.chars().all(|c| c.is_ascii() && !c.is_ascii_control()) {
                return Err("Code 128 accepts printable ASCII".into());
            }
            Ok(text.to_string())
        }
        Symbology::Code39 => {
            if text.len() > 48 {
                return Err("Code 39 payload is too long".into());
            }
            let up = text.to_ascii_uppercase();
            if !up.chars().all(|c| {
                c.is_ascii_digit()
                    || c.is_ascii_uppercase()
                    || matches!(c, ' ' | '-' | '.' | '$' | '/' | '+' | '%')
            }) {
                return Err("Code 39 accepts A–Z, 0–9, space, and - . $ / + %".into());
            }
            Ok(up)
        }
        Symbology::Ean13 => normalize_gs1(text, 12),
        Symbology::UpcA => normalize_gs1(text, 11),
        Symbology::Itf14 => {
            let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
            if digits.len() == 13 {
                return normalize_gs1(&digits, 13);
            }
            if digits.len() == 14 {
                return normalize_gs1(&digits, 13);
            }
            Err("ITF-14 needs 13 digits, or 14 digits with a check digit".into())
        }
    }
}

pub fn validate_code_props(widget_type: &str, props: &Value, payload: Option<&str>) -> Result<(), String> {
    validate_code_props_with_mode(widget_type, props, payload, false)
}

pub fn validate_code_props_with_mode(
    widget_type: &str,
    props: &Value,
    payload: Option<&str>,
    monochrome: bool,
) -> Result<(), String> {
    if !is_code_type(widget_type) {
        return Ok(());
    }
    if let Some(raw) = props.get("symbology").and_then(Value::as_str) {
        match Symbology::parse(raw) {
            None => return Err(format!("Unknown symbology '{raw}'")),
            Some(Symbology::MicroQr) => {
                return Err("Micro QR is not available: the server encoder does not support it".into());
            }
            Some(_) => {}
        }
    }
    let spec = props_from_value(widget_type, props);
    let mut fg = parse_hex_color(&spec.fg).ok_or("Foreground color must be a hex value")?;
    let mut bg = if spec.transparent_bg {
        (255, 255, 255)
    } else {
        parse_hex_color(&spec.bg).ok_or("Background color must be a hex value")?
    };
    if monochrome {
        fg = to_gray(fg);
        bg = to_gray(bg);
    }
    if !spec.transparent_bg && fg == bg {
        return Err("Foreground and background colors must be different".into());
    }
    if contrast_ratio(fg, bg) + 1e-9 < MIN_CONTRAST {
        return Err(format!(
            "Foreground and background contrast must be at least {MIN_CONTRAST:.0}:1 for scanners"
        ));
    }
    if !spec.logo_url.is_empty() {
        if spec.symbology.is_1d() {
            return Err("1D barcodes cannot include a center logo".into());
        }
        if !spec.symbology.allows_logo() {
            return Err("This symbology cannot include a center logo".into());
        }
        if let Some(raw_size) = props.get("logo_size").and_then(Value::as_f64) {
            if raw_size > LOGO_MAX_FRACTION + 1e-9 {
                return Err("Logo is larger than the safe center area".into());
            }
        }
    }
    let source = props.get("source").and_then(Value::as_str).unwrap_or("static");
    if source == "static" || source.is_empty() {
        if let Some(text) = payload {
            validate_payload(spec.symbology, text)?;
        } else {
            let text = props
                .get("text")
                .or_else(|| props.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !text.is_empty() {
                validate_payload(spec.symbology, text)?;
            }
        }
    }
    Ok(())
}

pub fn convert_widget(widget: &mut Value) -> bool {
    let raw = widget
        .get("widget_type")
        .or_else(|| widget.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !is_code_type(&raw) {
        return false;
    }
    let mut changed = false;
    if raw != WIRE {
        widget["widget_type"] = json!(WIRE);
        if widget.get("type").is_some() {
            widget["type"] = json!(WIRE);
        }
        changed = true;
    }
    if widget.get("props").is_none() {
        widget["props"] = json!({});
        changed = true;
    }
    let props = widget["props"].as_object_mut();
    let Some(props) = props else { return changed };
    if props.get("symbology").and_then(Value::as_str).unwrap_or("").is_empty() {
        let sym = match raw.as_str() {
            "barcode" | "code128" | "code-128" => "code128",
            _ => "qr",
        };
        props.insert("symbology".into(), json!(sym));
        changed = true;
    } else if let Some(parsed) = props.get("symbology").and_then(Value::as_str).and_then(Symbology::parse) {
        let canon = parsed.as_str();
        if props.get("symbology").and_then(Value::as_str) != Some(canon) {
            props.insert("symbology".into(), json!(canon));
            changed = true;
        }
    }
    changed
}

pub fn convert_widgets(widgets: &mut Value) -> bool {
    let Some(list) = widgets.as_array_mut() else { return false };
    let mut changed = false;
    for widget in list {
        if convert_widget(widget) {
            changed = true;
        }
    }
    changed
}

fn encode_hints(spec: &CodeProps) -> EncodeHints {
    let mut hints = EncodeHints::default();
    hints.ErrorCorrection = Some(spec.ecc.clone());
    if spec.quiet_zone {
        hints.Margin = Some(spec.quiet_zone_size.to_string());
    } else {
        hints.Margin = Some("0".into());
    }
    hints
}

pub fn encode_matrix(payload: &str, spec: &CodeProps) -> Result<(u32, u32, Vec<bool>), String> {
    let normalized = validate_payload(spec.symbology, payload)?;
    let writer = MultiFormatWriter;
    let hints = encode_hints(spec);
    let (w, h) = if spec.symbology.is_1d() { (2, 40) } else { (0, 0) };
    let matrix = writer
        .encode_with_hints(&normalized, &spec.symbology.rxing_format(), w, h, &hints)
        .map_err(|e| format!("encode: {e}"))?;
    let width = matrix.getWidth();
    let height = matrix.getHeight();
    let mut bits = vec![false; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            bits[(y * width + x) as usize] = matrix.get(x, y);
        }
    }
    Ok((width, height, bits))
}

fn qr_ec_level(ecc: &str) -> EcLevel {
    match ecc {
        "L" => EcLevel::L,
        "Q" => EcLevel::Q,
        "H" => EcLevel::H,
        _ => EcLevel::M,
    }
}

fn uses_legacy_qr(widget_type: &str, spec: &CodeProps) -> bool {
    spec.symbology == Symbology::Qr
        && spec.logo_url.is_empty()
        && spec.ecc == "M"
        && (widget_type == "qr" || widget_type == "qrcode" || widget_type == "qr_code" || widget_type == WIRE)
}

fn uses_legacy_code128(widget_type: &str, spec: &CodeProps) -> bool {
    spec.symbology == Symbology::Code128
        && spec.logo_url.is_empty()
        && (widget_type == "barcode" || widget_type == "code128" || widget_type == "code-128" || widget_type == WIRE)
}

fn set_black(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32) {
    if x < 0 || y < 0 || x >= cw as i32 || y >= ch as i32 {
        return;
    }
    canvas[(y as u32 * cw + x as u32) as usize] = 0;
}

fn draw_legacy_qr(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32, w: i32, h: i32, payload: &str) -> Result<(), String> {
    let data = if payload.is_empty() { "SCREENTRA" } else { payload };
    let code = QrCode::new(data.as_bytes()).map_err(|e| format!("qr: {e}"))?;
    blit_qr_modules(canvas, cw, ch, x, y, w, h, &code);
    Ok(())
}

fn blit_qr_modules(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32, w: i32, h: i32, code: &QrCode) {
    let modules = code.width() as i32;
    let side = w.min(h).max(1);
    let scale = (side / modules).max(1);
    let ox = x + (w - modules * scale) / 2;
    let oy = y + (h - modules * scale) / 2;
    for my in 0..modules {
        for mx in 0..modules {
            if code[(mx as usize, my as usize)] == qrcode::Color::Dark {
                for dy in 0..scale {
                    for dx in 0..scale {
                        set_black(canvas, cw, ch, ox + mx * scale + dx, oy + my * scale + dy);
                    }
                }
            }
        }
    }
}

fn code128_values(payload: &str) -> Vec<usize> {
    let data = if payload.is_empty() { "0" } else { payload };
    let mut values = vec![104];
    let mut checksum = 104usize;
    for (i, ch) in data.chars().enumerate() {
        let code = ch as u32;
        let value = if (32..=126).contains(&code) { (code - 32) as usize } else { 0 };
        values.push(value);
        checksum += value * (i + 1);
    }
    values.push(checksum % 103);
    values.push(106);
    values
}

fn draw_legacy_barcode(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32, w: i32, h: i32, payload: &str) {
    let values = code128_values(payload);
    let mut modules = String::new();
    for value in values {
        modules.push_str(CODE128[value.min(106)]);
    }
    modules.push_str("11");
    let quiet = 10;
    let total = modules.len() as i32 + quiet * 2;
    let scale = (w / total.max(1)).max(1);
    let bar_w = total * scale;
    let ox = x + ((w - bar_w) / 2).max(0);
    let top = y + 1;
    let bar_h = (h - 2).max(1);
    for (i, bit) in modules.chars().enumerate() {
        if bit != '1' {
            continue;
        }
        let bx = ox + (quiet + i as i32) * scale;
        for dy in 0..bar_h {
            for dx in 0..scale {
                set_black(canvas, cw, ch, bx + dx, top + dy);
            }
        }
    }
}

fn decode_logo_luma(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("logo: {e}"))?;
    let (w, h) = img.dimensions();
    let mut luma = vec![255u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let p = img.get_pixel(x, y);
            let a = p[3] as u16;
            let yv = ((p[0] as u16 * 30 + p[1] as u16 * 59 + p[2] as u16 * 11) / 100) as u8;
            luma[(y * w + x) as usize] = if a < 128 { 255 } else { yv };
        }
    }
    Ok((w, h, luma))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogoBox {
    pub knockout: i32,
    pub margin: i32,
    pub inner: i32,
}

/// Knock-out is `logo_size` of the symbol. The image is fitted inside that
/// box with a small margin, keeping aspect ratio.
pub fn logo_box(side: i32, logo_size: f64) -> LogoBox {
    let frac = logo_size.clamp(0.08, LOGO_MAX_FRACTION);
    let knockout = ((side.max(1) as f64) * frac).round().max(1.0) as i32;
    let margin = ((knockout as f64) * 0.08).round().max(1.0) as i32;
    let inner = (knockout - margin * 2).max(1);
    LogoBox {
        knockout,
        margin,
        inner,
    }
}

fn blit_logo(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    ox: i32,
    oy: i32,
    side: i32,
    spec: &CodeProps,
    logo: &[u8],
) -> Result<(), String> {
    let (lw, lh, luma) = decode_logo_luma(logo)?;
    let placed = logo_box(side, spec.logo_size);
    let lx = ox + (side - placed.knockout) / 2;
    let ly = oy + (side - placed.knockout) / 2;
    for dy in 0..placed.knockout {
        for dx in 0..placed.knockout {
            let px = lx + dx;
            let py = ly + dy;
            if px < 0 || py < 0 || px >= cw as i32 || py >= ch as i32 {
                continue;
            }
            canvas[(py as u32 * cw + px as u32) as usize] = 255;
        }
    }
    let (fit_w, fit_h) = if lw == 0 || lh == 0 {
        (placed.inner, placed.inner)
    } else if lw >= lh {
        (
            placed.inner,
            ((placed.inner as i64 * lh as i64) / lw as i64).max(1) as i32,
        )
    } else {
        (
            ((placed.inner as i64 * lw as i64) / lh as i64).max(1) as i32,
            placed.inner,
        )
    };
    let ix = lx + placed.margin + (placed.inner - fit_w) / 2;
    let iy = ly + placed.margin + (placed.inner - fit_h) / 2;
    for dy in 0..fit_h {
        for dx in 0..fit_w {
            let sx = (dx as u32 * lw / fit_w.max(1) as u32).min(lw.saturating_sub(1));
            let sy = (dy as u32 * lh / fit_h.max(1) as u32).min(lh.saturating_sub(1));
            let v = luma[(sy * lw + sx) as usize];
            let px = ix + dx;
            let py = iy + dy;
            if px < 0 || py < 0 || px >= cw as i32 || py >= ch as i32 {
                continue;
            }
            canvas[(py as u32 * cw + px as u32) as usize] = if v < 128 { 0 } else { 255 };
        }
    }
    Ok(())
}

fn blit_matrix(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    width: u32,
    height: u32,
    bits: &[bool],
) -> (i32, i32, i32) {
    let scale_x = (w / width.max(1) as i32).max(1);
    let scale_y = if height == width {
        scale_x
    } else {
        (h / height.max(1) as i32).max(1)
    };
    let draw_w = width as i32 * scale_x;
    let draw_h = height as i32 * scale_y;
    let ox = x + ((w - draw_w) / 2).max(0);
    let oy = y + ((h - draw_h) / 2).max(0);
    for my in 0..height {
        for mx in 0..width {
            if !bits[(my * width + mx) as usize] {
                continue;
            }
            for dy in 0..scale_y {
                for dx in 0..scale_x {
                    set_black(canvas, cw, ch, ox + mx as i32 * scale_x + dx, oy + my as i32 * scale_y + dy);
                }
            }
        }
    }
    (ox, oy, draw_w.min(draw_h))
}

/// Draw a code widget onto a 1-bit canvas. Invalid payloads draw nothing.
pub fn draw_on_canvas(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    widget_type: &str,
    props: &Value,
    payload: &str,
    logo_bytes: Option<&[u8]>,
) -> Result<(), String> {
    let spec = props_from_value(widget_type, props);
    if payload.trim().is_empty() && spec.symbology == Symbology::Qr && uses_legacy_qr(widget_type, &spec) {
        return draw_legacy_qr(canvas, cw, ch, x, y, w, h, payload);
    }
    if validate_payload(spec.symbology, payload).is_err() && !(payload.is_empty() && spec.symbology == Symbology::Code128 && uses_legacy_code128(widget_type, &spec)) {
        if payload.is_empty() && uses_legacy_qr(widget_type, &spec) {
            return draw_legacy_qr(canvas, cw, ch, x, y, w, h, payload);
        }
        return Ok(());
    }
    if uses_legacy_qr(widget_type, &spec) {
        return draw_legacy_qr(canvas, cw, ch, x, y, w, h, payload);
    }
    if spec.symbology == Symbology::Qr && spec.logo_url.is_empty() && spec.ecc != "M" {
        let data = if payload.is_empty() { "SCREENTRA" } else { payload };
        let code = QrCode::with_error_correction_level(data.as_bytes(), qr_ec_level(&spec.ecc))
            .map_err(|e| format!("qr: {e}"))?;
        blit_qr_modules(canvas, cw, ch, x, y, w, h, &code);
        return Ok(());
    }
    if uses_legacy_code128(widget_type, &spec) {
        draw_legacy_barcode(canvas, cw, ch, x, y, w, h, payload);
        return Ok(());
    }
    let encoded_payload = if payload.trim().is_empty() { "SCREENTRA" } else { payload };
    let (mw, mh, bits) = encode_matrix(encoded_payload, &spec)?;
    let (ox, oy, side) = blit_matrix(canvas, cw, ch, x, y, w, h, mw, mh, &bits);
    if spec.symbology.allows_logo() && !spec.logo_url.is_empty() {
        let loaded = if logo_bytes.is_none() {
            load_logo_bytes(&spec.logo_url)
        } else {
            None
        };
        let bytes = logo_bytes.or(loaded.as_deref()).ok_or_else(|| {
            format!("Center logo could not be loaded: {}", spec.logo_url)
        })?;
        blit_logo(canvas, cw, ch, ox, oy, side, &spec, bytes)?;
    }
    Ok(())
}

/// Render a personalized code to an 8-bit luma image (for scan self-checks).
pub fn render_luma(payload: &str, spec: &CodeProps, logo: Option<&[u8]>, size: u32) -> Result<(u32, u32, Vec<u8>), String> {
    let (mw, mh, bits) = encode_matrix(payload, spec)?;
    let scale = (size / mw.max(mh).max(1)).max(3);
    let pad = scale * 4;
    let width = mw * scale + pad * 2;
    let height = mh * scale + pad * 2;
    let fg = parse_hex_color(&spec.fg).unwrap_or((0, 0, 0));
    let bg = if spec.transparent_bg {
        (255, 255, 255)
    } else {
        parse_hex_color(&spec.bg).unwrap_or((255, 255, 255))
    };
    let fg_y = relative_luminance(fg);
    let bg_y = relative_luminance(bg);
    let fg_l = (fg_y * 255.0).round() as u8;
    let bg_l = (bg_y * 255.0).round() as u8;
    let mut pixels = vec![bg_l; (width * height) as usize];
    for y in 0..mh {
        for x in 0..mw {
            if !bits[(y * mw + x) as usize] {
                continue;
            }
            for dy in 0..scale {
                for dx in 0..scale {
                    pixels[((pad + y * scale + dy) * width + (pad + x * scale + dx)) as usize] = fg_l;
                }
            }
        }
    }
    if spec.symbology.allows_logo() && !spec.logo_url.is_empty() {
        let Some(bytes) = logo else {
            return Err(format!("Center logo could not be loaded: {}", spec.logo_url));
        };
        let mut canvas: Vec<u8> = pixels.iter().map(|p| if *p < 128 { 0 } else { 255 }).collect();
        blit_logo(
            &mut canvas,
            width,
            height,
            pad as i32,
            pad as i32,
            (mw.min(mh) * scale) as i32,
            spec,
            bytes,
        )?;
        for (i, v) in canvas.iter().enumerate() {
            pixels[i] = if *v == 0 { fg_l } else { bg_l };
        }
    }
    Ok((width, height, pixels))
}

pub fn decode_luma(pixels: &[u8], width: u32, height: u32) -> Result<String, String> {
    let source = Luma8Source::new_with_slice(pixels, width, height).map_err(|e| e.to_string())?;
    let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(source));
    let mut reader = MultiFormatReader::default();
    let mut hints = DecodeHints::default();
    hints.TryHarder = Some(true);
    reader
        .decode_with_hints(&mut bitmap, &hints)
        .map(|r| r.getText().to_string())
        .map_err(|e| format!("decode: {e}"))
}

fn parse_upload_url(url: &str) -> Option<(&str, &str)> {
    let path = url.trim();
    let rest = path.strip_prefix("/uploads/")?;
    let (category, name) = rest.split_once('/')?;
    if name.contains("..") || name.contains('/') || category.is_empty() || name.is_empty() {
        return None;
    }
    Some((category, name))
}

pub fn load_logo_bytes(url: &str) -> Option<Vec<u8>> {
    let (category, name) = parse_upload_url(url)?;
    crate::storage::default_storage()
        .read_bounded(category, name, 4 * 1024 * 1024)
        .ok()
}

pub async fn load_logo_bytes_resolved(
    repo: &crate::api::ClientRepository,
    url: &str,
) -> Option<Vec<u8>> {
    if let Some(bytes) = load_logo_bytes(url) {
        return Some(bytes);
    }
    let (category, name) = parse_upload_url(url)?;
    let store = repo.postgres_store();
    let resolved = crate::media_catalog::resolve_upload_name(&store, category, name)
        .await
        .ok()
        .flatten()?;
    crate::storage::default_storage()
        .read_bounded(category, &resolved.stored_name, 4 * 1024 * 1024)
        .ok()
}

pub async fn collect_logo_images_resolved(
    repo: &crate::api::ClientRepository,
    widgets: &[Value],
) -> std::collections::HashMap<String, Vec<u8>> {
    let mut images = std::collections::HashMap::new();
    for widget in widgets {
        let props = widget.get("props").cloned().unwrap_or(json!({}));
        let url = props
            .get("logo_url")
            .or_else(|| props.get("logo"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if url.is_empty() {
            continue;
        }
        if let Some(bytes) = load_logo_bytes_resolved(repo, url).await {
            images.insert(url.to_string(), bytes);
        }
    }
    images
}

#[allow(dead_code)]
fn _keep_map(_: &Map<String, Value>) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(sym: Symbology) -> CodeProps {
        CodeProps {
            symbology: sym,
            fg: "#000000".into(),
            bg: "#ffffff".into(),
            transparent_bg: false,
            ecc: "M".into(),
            quiet_zone: true,
            quiet_zone_size: 4,
            logo_url: String::new(),
            logo_size: 0.18,
        }
    }

    fn sample(sym: Symbology) -> &'static str {
        match sym {
            Symbology::Qr => "SCREENTRA",
            Symbology::MicroQr => "PASS42",
            Symbology::DataMatrix => "DM-1001",
            Symbology::Aztec => "AZTEC-OK",
            Symbology::Pdf417 => "PDF417-OK",
            Symbology::Code128 => "ABC-123",
            Symbology::Code39 => "CODE39",
            Symbology::Ean13 => "5901234123457",
            Symbology::UpcA => "036000291452",
            Symbology::Itf14 => "10012345000017",
        }
    }

    #[test]
    fn every_symbology_encodes_and_decodes() {
        for sym in [
            Symbology::Qr,
            Symbology::DataMatrix,
            Symbology::Aztec,
            Symbology::Pdf417,
            Symbology::Code128,
            Symbology::Code39,
            Symbology::Ean13,
            Symbology::UpcA,
            Symbology::Itf14,
        ] {
            let payload = sample(sym);
            let normalized = validate_payload(sym, payload).expect(sym.as_str());
            let (w, h, pixels) = render_luma(&normalized, &spec(sym), None, 256).unwrap_or_else(|e| panic!("{}: {e}", sym.as_str()));
            let decoded = decode_luma(&pixels, w, h).unwrap_or_else(|e| panic!("{} decode: {e}", sym.as_str()));
            assert!(
                decoded == normalized || decoded.contains(&normalized) || normalized.contains(&decoded),
                "{} decoded {decoded:?} from {normalized:?}",
                sym.as_str()
            );
        }
    }

    #[test]
    fn contrast_and_identical_colors_are_rejected() {
        let mut props = json!({"symbology":"qr","text":"HELLO","color":"#777777","background":"#888888"});
        assert!(validate_code_props("code", &props, Some("HELLO")).is_err());
        props["color"] = json!("#000000");
        props["background"] = json!("#000000");
        assert!(validate_code_props("code", &props, Some("HELLO")).is_err());
        props["background"] = json!("#ffffff");
        assert!(validate_code_props("code", &props, Some("HELLO")).is_ok());
    }

    #[test]
    fn invalid_payloads_are_rejected() {
        assert!(validate_payload(Symbology::Ean13, "123").is_err());
        assert!(validate_payload(Symbology::Ean13, "5901234123450").is_err());
        assert!(validate_payload(Symbology::Code39, "nope!").is_err());
        assert!(validate_payload(Symbology::UpcA, "036000291452").is_ok());
        assert!(validate_payload(Symbology::Itf14, "10012345000017").is_ok());
    }

    #[test]
    fn logo_is_blocked_on_1d_and_capped() {
        let props = json!({"symbology":"code128","text":"ABC-123","logo_url":"/uploads/images/logo.png"});
        assert!(validate_code_props("code", &props, Some("ABC-123")).is_err());
        let props = json!({"symbology":"qr","text":"HELLO","logo_url":"/uploads/images/logo.png","logo_size":0.4});
        assert!(validate_code_props("code", &props, Some("HELLO")).is_err());
    }

    #[test]
    fn inverted_qr_is_warned_but_allowed_when_contrast_holds() {
        let props = json!({"symbology":"qr","text":"HELLO","color":"#ffffff","background":"#000000"});
        assert!(validate_code_props("code", &props, Some("HELLO")).is_ok());
        assert!(inverted_qr_warning(&props_from_value("code", &props)));
    }

    #[test]
    fn conversion_maps_qr_and_barcode_idempotently() {
        let mut widgets = json!([
            {"id":"q","widget_type":"qr","props":{"text":"SCREENTRA","source":"static"}},
            {"id":"b","widget_type":"barcode","props":{"text":"ABC-123","symbology":"code128"}}
        ]);
        assert!(convert_widgets(&mut widgets));
        assert_eq!(widgets[0]["widget_type"], "code");
        assert_eq!(widgets[0]["props"]["symbology"], "qr");
        assert_eq!(widgets[1]["widget_type"], "code");
        assert_eq!(widgets[1]["props"]["symbology"], "code128");
        assert!(!convert_widgets(&mut widgets));
    }

    #[test]
    fn personalized_qr_with_logo_still_decodes() {
        let mut img = image::RgbaImage::from_pixel(32, 32, image::Rgba([0, 0, 0, 255]));
        for y in 8..24 {
            for x in 8..24 {
                img.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
            }
        }
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let mut s = spec(Symbology::Qr);
        s.ecc = "H".into();
        s.logo_url = "logo".into();
        s.logo_size = 0.18;
        s.fg = "#102040".into();
        s.bg = "#f4f0e0".into();
        let mut plain_spec = spec(Symbology::Qr);
        plain_spec.ecc = "H".into();
        let payload = "SCREENTRA-LABEL-RECORD-0001";
        let mut hspec = spec(Symbology::Qr);
        hspec.ecc = "H".into();
        hspec.logo_url = "logo".into();
        hspec.logo_size = 0.18;
        let (w1, h1, bw) = render_luma(payload, &hspec, Some(&png), 400).unwrap();
        assert_eq!(decode_luma(&bw, w1, h1).expect("black/white QR with logo should scan"), payload);
        s.logo_size = 0.18;
        let (w, h, pixels) = render_luma(payload, &s, Some(&png), 400).unwrap();
        let decoded = decode_luma(&pixels, w, h).expect("personalized QR should scan");
        assert_eq!(decoded, payload);
    }

    #[test]
    fn mono_labels_validate_contrast_on_grayscale_values() {
        // Black on blue can pass color contrast, but the gray values sit too
        // close for a 4:1 scanner contrast check.
        let props = json!({"symbology":"qr","text":"HELLO","color":"#000000","background":"#0066ff"});
        assert!(validate_code_props("code", &props, Some("HELLO")).is_ok());
        assert!(validate_code_props_with_mode("code", &props, Some("HELLO"), true).is_err());
        let ok = json!({"symbology":"qr","text":"HELLO","color":"#000000","background":"#ffffff"});
        assert!(validate_code_props_with_mode("code", &ok, Some("HELLO"), true).is_ok());
    }

    #[test]
    fn color_logo_is_thresholded_and_still_scans() {
        let mut img = image::RgbaImage::from_pixel(32, 32, image::Rgba([220, 30, 30, 255]));
        for y in 8..24 {
            for x in 8..24 {
                img.put_pixel(x, y, image::Rgba([30, 90, 220, 255]));
            }
        }
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let mut s = spec(Symbology::Qr);
        s.ecc = "H".into();
        s.logo_url = "logo".into();
        s.logo_size = 0.18;
        let payload = "SCREENTRA-MONO-LOGO";
        let (w, h, pixels) = render_luma(payload, &s, Some(&png), 400).unwrap();
        let dark = pixels.iter().filter(|p| **p < 128).count();
        let light = pixels.iter().filter(|p| **p >= 128).count();
        assert!(dark > 0 && light > 0, "thresholded logo should keep black and white pixels");
        assert_eq!(decode_luma(&pixels, w, h).expect("mono logo QR should scan"), payload);

        let mut canvas = vec![255u8; 240 * 240];
        draw_on_canvas(
            &mut canvas, 240, 240, 10, 10, 220, 220, "code",
            &json!({"symbology":"qr","text":payload,"logo_url":"/uploads/images/missing-logo.png","logo_size":0.18,"ecc":"H"}),
            payload,
            Some(&png),
        ).unwrap();
        assert!(canvas.contains(&0), "printed canvas should include the thresholded logo");
    }

    #[test]
    fn logo_box_matches_chosen_size_with_inner_margin() {
        let placed = logo_box(200, 0.18);
        assert_eq!(placed.knockout, 36);
        assert_eq!(placed.margin, 3);
        assert_eq!(placed.inner, 30);
        let capped = logo_box(200, 0.22);
        assert_eq!(capped.knockout, 44);
        assert!(capped.inner < capped.knockout);
        assert!(capped.inner > placed.inner);
        let wide = logo_box(100, 0.18);
        assert_eq!(wide.knockout, 18);
        assert!(wide.inner >= 14, "logo should fill most of the knock-out");
    }

    #[test]
    fn missing_logo_bytes_are_not_dropped_silently() {
        let mut canvas = vec![255u8; 200 * 200];
        let err = draw_on_canvas(
            &mut canvas, 200, 200, 8, 8, 180, 180, "code",
            &json!({"symbology":"qr","text":"HELLO","logo_url":"/uploads/images/does-not-exist.png","ecc":"H"}),
            "HELLO",
            None,
        ).unwrap_err();
        assert!(err.contains("Center logo could not be loaded"), "{err}");
    }
}
