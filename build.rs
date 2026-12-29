fn main() {
    linker_be_nice();
    println!("cargo:rustc-link-arg=-Tlinkall.x");
    generate_bitmap_fonts();
}

fn hint(msg: &str) {
    eprintln!();
    eprintln!("hint: {msg}");
    eprintln!();
}

fn linker_be_nice() {
    let args: Vec<String> = std::env::args().collect();
    // --error-handling-script passes two args: kind and symbol
    if args.len() >= 3 {
        let kind = &args[1];
        let what = &args[2];

        match kind.as_str() {
            "undefined-symbol" => match what.as_str() {
                what if what.starts_with("_defmt_") => hint(
                    "`defmt` not found - make sure `defmt.x` is added as a linker script and you have included `use defmt_rtt as _;`",
                ),
                "_stack_start" => hint("is the linker script `linkall.x` missing?"),
                what if what.starts_with("esp_rtos_") => hint(
                    "`esp-radio` has no scheduler enabled. make sure you have initialized `esp-rtos` or provided an external scheduler.",
                ),
                "embedded_test_linker_file_not_added_to_rustflags" => hint(
                    "`embedded-test` not found - make sure `embedded-test.x` is added as a linker script for tests",
                ),
                "free"
                | "malloc"
                | "calloc"
                | "get_free_internal_heap_size"
                | "malloc_internal"
                | "realloc_internal"
                | "calloc_internal"
                | "free_internal" => hint(
                    "did you forget the `esp-alloc` dependency or didn't enable the `compat` feature on it?",
                ),
                _ => (),
            },
            _ => {
                std::process::exit(1);
            }
        }

        std::process::exit(0);
    }

    if !std::env::var("TARGET")
        .unwrap_or_default()
        .starts_with("xtensa-")
    {
        println!(
            "cargo:rustc-link-arg=--error-handling-script={}",
            std::env::current_exe().unwrap().display()
        );
    }
}

// build-time font rasterisation: scan assets/fonts/ for TTFs, classify
// by weight/style, rasterise to 1-bit bitmaps, emit font_data.rs.
//
// five size tiers: XSmall / Small / Medium / Large / XLarge
// two glyph sets per font:
//   ascii 0x20-0x7E (contiguous direct-indexed table)
//   extended unicode (sorted codepoint table, binary-searched at runtime)
//
// extended set covers latin-1 supplement, common punctuation (smart
// quotes, dashes, ellipsis, bullet), and a handful of currency/math
// symbols, enough for the vast majority of european-language epubs.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

// body sizes (px): 0=XSmall 1=Small 2=Medium 3=Large 4=XLarge
const BODY_PX: [(f32, &str); 5] = [
    (19.0, "XSMALL"),
    (23.0, "SMALL"),
    (28.0, "MEDIUM"),
    (35.0, "LARGE"),
    (43.0, "XLARGE"),
];

// Heading sizes scale proportionally
const HEADING_PX: [(f32, &str); 5] = [
    (27.0, "XSMALL"),
    (32.0, "SMALL"),
    (38.0, "MEDIUM"),
    (46.0, "LARGE"),
    (56.0, "XLARGE"),
];

// Compact UI chrome font (status bar, control tiles, button hints)
const CHROME_PX: f32 = 16.0;

// fontdue coverage threshold; values >= this become black
const THRESHOLD: u8 = 100;

// ASCII range (direct-indexed)
const FIRST_CHAR: u8 = 0x20;
const LAST_CHAR: u8 = 0x7E;
const GLYPH_COUNT: usize = (LAST_CHAR - FIRST_CHAR + 1) as usize;

// build the sorted list of extended unicode codepoints to rasterise
fn extended_codepoints() -> Vec<u32> {
    let mut cps: Vec<u32> = Vec::new();

    // latin-1 supplement (0x00A0-0x00FF): accented letters, symbols
    // skip 0x00A0 (NBSP) and 0x00AD (soft hyphen), they are whitespace
    for cp in 0x00A1..=0x00FFu32 {
        if cp == 0x00AD {
            continue; // soft hyphen, handled as whitespace
        }
        cps.push(cp);
    }

    // Latin Extended-A: most common characters in European languages
    // Czech, Polish, Hungarian, Turkish, Romanian, etc.
    let latin_ext_a: &[u32] = &[
        0x0100, 0x0101, // Āā
        0x0102, 0x0103, // Ăă
        0x0104, 0x0105, // Ąą
        0x0106, 0x0107, // Ćć
        0x010C, 0x010D, // Čč
        0x010E, 0x010F, // Ďď
        0x0110, 0x0111, // Đđ
        0x0118, 0x0119, // Ęę
        0x011A, 0x011B, // Ěě
        0x011E, 0x011F, // Ğğ
        0x0130, 0x0131, // İı
        0x0141, 0x0142, // Łł
        0x0143, 0x0144, // Ńń
        0x0147, 0x0148, // Ňň
        0x0150, 0x0151, // Őő
        0x0152, 0x0153, // Œœ
        0x0158, 0x0159, // Řř
        0x015A, 0x015B, // Śś
        0x015E, 0x015F, // Şş
        0x0160, 0x0161, // Šš
        0x0162, 0x0163, // Ţţ
        0x0164, 0x0165, // Ťť
        0x016E, 0x016F, // Ůů
        0x0170, 0x0171, // Űű
        0x0178, // Ÿ
        0x0179, 0x017A, // Źź
        0x017B, 0x017C, // Żż
        0x017D, 0x017E, // Žž
    ];
    cps.extend_from_slice(latin_ext_a);

    // General Punctuation: hyphens, dashes, quotes, ellipsis, bullet
    let punctuation: &[u32] = &[
        0x2010, // ‐ hyphen
        0x2011, // ‑ non-breaking hyphen
        0x2012, // ‒ figure dash
        0x2013, // – en dash
        0x2014, // — em dash
        0x2015, // ― horizontal bar
        0x2018, // ' left single quotation mark
        0x2019, // ' right single quotation mark
        0x201A, // ‚ single low-9 quotation mark
        0x201B, // ‛ single high-reversed-9
        0x201C, // " left double quotation mark
        0x201D, // " right double quotation mark
        0x201E, // „ double low-9 quotation mark
        0x201F, // ‟ double high-reversed-9
        0x2022, // • bullet
        0x2026, // … horizontal ellipsis
        0x2032, // ′ prime
        0x2033, // ″ double prime
        0x2039, // ‹ single left-pointing angle quotation
        0x203A, // › single right-pointing angle quotation
    ];
    cps.extend_from_slice(punctuation);

    // Currency symbols (common ones for e-books)
    let currency: &[u32] = &[
        0x00A2, // ¢ cent sign (already in Latin-1, but explicit)
        0x00A3, // £ pound sign (already in Latin-1)
        0x00A5, // ¥ yen sign (already in Latin-1)
        0x20AC, // € euro sign
        0x20A3, // ₣ french franc
        0x20A4, // ₤ lira sign
        0x20A7, // ₧ peseta sign
        0x20A9, // ₩ won sign
        0x20B9, // ₹ indian rupee
        0x20BD, // ₽ ruble sign
    ];
    cps.extend_from_slice(currency);

    // Math symbols (common in books)
    let math: &[u32] = &[
        0x00B1, // ± plus-minus (already in Latin-1)
        0x00D7, // × multiplication (already in Latin-1)
        0x00F7, // ÷ division (already in Latin-1)
        0x2212, // − minus sign
        0x2260, // ≠ not equal to
        0x2264, // ≤ less than or equal to
        0x2265, // ≥ greater than or equal to
        0x2248, // ≈ almost equal to
        0x221E, // ∞ infinity
        0x221A, // √ square root
        0x03C0, // π pi (Greek letter)
        0x00B0, // ° degree sign (already in Latin-1)
        0x2030, // ‰ per mille sign
        0x2070, // ⁰ superscript 0
        0x00B9, // ¹ superscript 1 (already in Latin-1)
        0x00B2, // ² superscript 2 (already in Latin-1)
        0x00B3, // ³ superscript 3 (already in Latin-1)
        0x2074, // ⁴ superscript 4
        0x2075, // ⁵ superscript 5
        0x2076, // ⁶ superscript 6
        0x2077, // ⁷ superscript 7
        0x2078, // ⁸ superscript 8
        0x2079, // ⁹ superscript 9
    ];
    cps.extend_from_slice(math);

    // Arrows (useful for navigation hints, diagrams)
    let arrows: &[u32] = &[
        0x2190, // ← leftwards arrow
        0x2191, // ↑ upwards arrow
        0x2192, // → rightwards arrow
        0x2193, // ↓ downwards arrow
        0x2194, // ↔ left right arrow
        0x2195, // ↕ up down arrow
        0x21D0, // ⇐ leftwards double arrow
        0x21D2, // ⇒ rightwards double arrow
        0x21D4, // ⇔ left right double arrow
    ];
    cps.extend_from_slice(arrows);

    // Miscellaneous symbols (common in e-books)
    let misc: &[u32] = &[
        0x2122, // ™ trade mark sign
        0x00A9, // © copyright (already in Latin-1)
        0x00AE, // ® registered (already in Latin-1)
        0x2020, // † dagger
        0x2021, // ‡ double dagger
        0x2023, // ‣ triangular bullet
        0x25A0, // ■ black square
        0x25A1, // □ white square
        0x25CF, // ● black circle
        0x25CB, // ○ white circle
        0x2605, // ★ black star
        0x2606, // ☆ white star
        0x2713, // ✓ check mark
        0x2717, // ✗ ballot x
        0x00A7, // § section sign (already in Latin-1)
        0x00B6, // ¶ pilcrow / paragraph sign (already in Latin-1)
    ];
    cps.extend_from_slice(misc);

    // Additional Latin Extended-B for more complete European language support
    let latin_ext_b: &[u32] = &[
        0x0180, // ƀ b with stroke (Croatian)
        0x0192, // ƒ f with hook (Dutch florin)
        0x01A0, 0x01A1, // Ơơ O with horn (Vietnamese)
        0x01AF, 0x01B0, // Ưư U with horn (Vietnamese)
        0x01CD, 0x01CE, // Ǎǎ A with caron
        0x01CF, 0x01D0, // Ǐǐ I with caron
        0x01D1, 0x01D2, // Ǒǒ O with caron
        0x01D3, 0x01D4, // Ǔǔ U with caron
        0x0218, 0x0219, // Șș S with comma below (Romanian)
        0x021A, 0x021B, // Țț T with comma below (Romanian)
    ];
    cps.extend_from_slice(latin_ext_b);

    cps.sort();
    cps.dedup();
    cps
}

// find first .ttf in dir whose name contains all keywords (case-insensitive);
// excludes BoldItalic unless explicitly requested
fn find_ttf(dir: &Path, keywords: &[&str]) -> Option<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return None;
    };
    let mut candidates: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .map(|e| e.eq_ignore_ascii_case("ttf"))
                .unwrap_or(false)
        })
        .collect();
    candidates.sort();

    for path in &candidates {
        let stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();

        let all_match = keywords.iter().all(|kw| stem.contains(&kw.to_lowercase()));
        if !all_match {
            continue;
        }

        // reject BoldItalic when looking for just Bold or just Italic
        if keywords.len() == 1 {
            if keywords[0].eq_ignore_ascii_case("Bold") && stem.contains("italic") {
                continue;
            }
            if keywords[0].eq_ignore_ascii_case("Italic") && stem.contains("bold") {
                continue;
            }
        }

        return Some(path.clone());
    }
    None
}

pub fn generate_bitmap_fonts() {
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let dest = Path::new(&out_dir).join("font_data.rs");
    let mut out = fs::File::create(&dest).unwrap();

    let font_dir = if Path::new("assets/fonts").exists() {
        Path::new("assets/fonts")
    } else {
        Path::new("../assets/fonts")
    };

    // discover TTFs and classify by style
    let regular = find_ttf(font_dir, &["Regular"]);
    let bold = find_ttf(font_dir, &["Bold"]);
    let italic = find_ttf(font_dir, &["Italic"]);

    // re-run build if any TTF changes
    if let Some(ref p) = regular {
        println!("cargo:rerun-if-changed={}", p.display());
    }
    if let Some(ref p) = bold {
        println!("cargo:rerun-if-changed={}", p.display());
    }
    if let Some(ref p) = italic {
        println!("cargo:rerun-if-changed={}", p.display());
    }
    println!("cargo:rerun-if-changed=assets/fonts");

    let ext_codepoints = extended_codepoints();

    // header
    writeln!(out, "// AUTO-GENERATED by build.rs - do not edit").unwrap();
    writeln!(
        out,
        "use crate::fonts::bitmap::{{BitmapFont, BitmapGlyph, GLYPH_COUNT}};"
    )
    .unwrap();
    writeln!(out).unwrap();

    let has_regular = regular.is_some();
    writeln!(out, "pub const HAS_REGULAR: bool = {};", has_regular).unwrap();
    writeln!(out).unwrap();

    // Shared sorted extended codepoint table referenced by every BitmapFont.
    let ext_count = ext_codepoints.len();
    writeln!(out, "static EXT_CODEPOINTS: [u16; {ext_count}] = [").unwrap();
    let mut col = 0;
    for &cp in &ext_codepoints {
        assert!(cp <= u16::MAX as u32, "extended codepoint exceeds u16");
        if col == 0 {
            write!(out, "    ").unwrap();
        }
        write!(out, "0x{cp:04X},").unwrap();
        col += 1;
        if col >= 10 {
            writeln!(out).unwrap();
            col = 0;
        }
    }
    if col > 0 {
        writeln!(out).unwrap();
    }
    writeln!(out, "];").unwrap();
    writeln!(out).unwrap();

    // regular
    if let Some(ref path) = regular {
        let data = fs::read(path).unwrap();
        let font = fontdue::Font::from_bytes(data.as_slice(), fontdue::FontSettings::default())
            .expect("failed to parse regular TTF");
        eprintln!(
            "cargo:warning=font: rasterising {} ({} glyphs, {} ext codepoints) body {:.0}/{:.0}/{:.0}/{:.0}/{:.0} px heading {:.0}/{:.0}/{:.0}/{:.0}/{:.0} px",
            path.file_name().unwrap().to_string_lossy(),
            font.glyph_count(),
            ext_codepoints.len(),
            BODY_PX[0].0,
            BODY_PX[1].0,
            BODY_PX[2].0,
            BODY_PX[3].0,
            BODY_PX[4].0,
            HEADING_PX[0].0,
            HEADING_PX[1].0,
            HEADING_PX[2].0,
            HEADING_PX[3].0,
            HEADING_PX[4].0,
        );
        emit_font(&mut out, &font, "REGULAR_CHROME", CHROME_PX, &ext_codepoints);
        for (px, suffix) in &BODY_PX {
            emit_font(
                &mut out,
                &font,
                &format!("REGULAR_BODY_{suffix}"),
                *px,
                &ext_codepoints,
            );
        }
        for (px, suffix) in &HEADING_PX {
            emit_font(
                &mut out,
                &font,
                &format!("REGULAR_HEADING_{suffix}"),
                *px,
                &ext_codepoints,
            );
        }
    } else {
        emit_stub(&mut out, "REGULAR_CHROME");
        for (_px, suffix) in &BODY_PX {
            emit_stub(&mut out, &format!("REGULAR_BODY_{suffix}"));
        }
        for (_px, suffix) in &HEADING_PX {
            emit_stub(&mut out, &format!("REGULAR_HEADING_{suffix}"));
        }
    }

    // bold & italic: body sizes only
    for (path, prefix, label) in [
        (&bold, "BOLD_BODY", "bold"),
        (&italic, "ITALIC_BODY", "italic"),
    ] {
        if let Some(path) = path {
            let data = fs::read(path).unwrap();
            let font = fontdue::Font::from_bytes(data.as_slice(), fontdue::FontSettings::default())
                .unwrap_or_else(|_| panic!("failed to parse {} TTF", label));
            eprintln!(
                "cargo:warning=font: rasterising {} body {:.0}/{:.0}/{:.0}/{:.0}/{:.0} px",
                path.file_name().unwrap().to_string_lossy(),
                BODY_PX[0].0,
                BODY_PX[1].0,
                BODY_PX[2].0,
                BODY_PX[3].0,
                BODY_PX[4].0,
            );
            for (px, suffix) in &BODY_PX {
                emit_font(
                    &mut out,
                    &font,
                    &format!("{prefix}_{suffix}"),
                    *px,
                    &ext_codepoints,
                );
            }
        } else {
            for (_px, suffix) in &BODY_PX {
                emit_stub(&mut out, &format!("{prefix}_{suffix}"));
            }
        }
    }
}

struct RasterGlyph {
    advance: u8,
    offset_x: i8,
    offset_y: i8,
    width: u8,
    height: u8,
    bits: Vec<u8>,
    #[cfg(feature = "picco")]
    aa_lo_bits: Vec<u8>,
    #[cfg(feature = "picco")]
    aa_hi_bits: Vec<u8>,
}

// Quantize fontdue 8-bit coverage into 4 native e-ink levels tuned for the
// SE0400NQW47 glass (measured gray levels: white 0%, light 22%, dark 64%, black 100%).
// 0 = white, 1 = light gray, 2 = dark gray, 3 = black.
#[cfg(feature = "picco")]
#[inline]
fn quantize_4gray(coverage: u8) -> u8 {
    if coverage < 40 {
        0
    } else if coverage < 112 {
        1
    } else if coverage < 184 {
        2
    } else {
        3
    }
}

fn rasterize_char(font: &fontdue::Font, ch: char, px: f32) -> RasterGlyph {
    let (metrics, coverage) = font.rasterize(ch, px);
    let w = metrics.width;
    let h = metrics.height;
    let row_bytes = w.div_ceil(8);

    // pack coverage to 1-bit MSB-first (+ 2-plane 4-level grayscale on Picco)
    let mut bits = Vec::with_capacity(row_bytes * h);
    #[cfg(feature = "picco")]
    let mut aa_lo_bits = Vec::with_capacity(row_bytes * h);
    #[cfg(feature = "picco")]
    let mut aa_hi_bits = Vec::with_capacity(row_bytes * h);
    for y in 0..h {
        for bx in 0..row_bytes {
            let mut byte = 0u8;
            #[cfg(feature = "picco")]
            let mut lo_byte = 0u8;
            #[cfg(feature = "picco")]
            let mut hi_byte = 0u8;
            for bit in 0..8usize {
                let x = bx * 8 + bit;
                if x < w {
                    let cov = coverage[y * w + x];
                    if cov >= THRESHOLD {
                        byte |= 1 << (7 - bit);
                    }
                    #[cfg(feature = "picco")]
                    {
                        let level = quantize_4gray(cov);
                        if level & 1 != 0 {
                            lo_byte |= 1 << (7 - bit);
                        }
                        if level & 2 != 0 {
                            hi_byte |= 1 << (7 - bit);
                        }
                    }
                }
            }
            bits.push(byte);
            #[cfg(feature = "picco")]
            {
                aa_lo_bits.push(lo_byte);
                aa_hi_bits.push(hi_byte);
            }
        }
    }

    // offset_y: baseline to top row (y-down screen space).
    // fontdue ymin = baseline to bottom edge; top = ymin+h above baseline;
    // negate for screen coords.
    let offset_y = -metrics.ymin - (h as i32);

    RasterGlyph {
        advance: (metrics.advance_width + 0.5) as u8,
        offset_x: (metrics.xmin).clamp(-128, 127) as i8,
        offset_y: offset_y.clamp(-128, 127) as i8,
        width: w.min(255) as u8,
        height: h.min(255) as u8,
        bits,
        #[cfg(feature = "picco")]
        aa_lo_bits,
        #[cfg(feature = "picco")]
        aa_hi_bits,
    }
}

#[derive(Clone, Copy)]
enum BitmapPlane {
    Bw,
    #[cfg(feature = "picco")]
    AaLo,
    #[cfg(feature = "picco")]
    AaHi,
}

fn emit_font(
    out: &mut fs::File,
    font: &fontdue::Font,
    name: &str,
    px: f32,
    ext_codepoints: &[u32],
) {
    // line metrics
    let lm = font
        .horizontal_line_metrics(px)
        .expect("font has no horizontal metrics");
    let line_height = lm.new_line_size.ceil() as u16;
    let ascent = lm.ascent.ceil() as u16;

    // ascii glyphs (direct-indexed 0x20-0x7E)

    let mut ascii_glyphs: Vec<RasterGlyph> = Vec::with_capacity(GLYPH_COUNT);
    let mut ascii_bits_total: usize = 0;

    for code in FIRST_CHAR..=LAST_CHAR {
        let g = rasterize_char(font, code as char, px);
        ascii_bits_total += g.bits.len();
        ascii_glyphs.push(g);
    }

    // emit ASCII glyph table + bitmaps
    let ascii_labels: Vec<String> = (FIRST_CHAR..=LAST_CHAR)
        .map(|c| format!("{:?}", c as char))
        .collect();
    emit_glyph_table(
        out,
        &format!("{name}_GLYPHS"),
        "GLYPH_COUNT",
        &ascii_glyphs,
        &ascii_labels,
    );
    emit_glyph_bitmaps(
        out,
        &format!("{name}_BITMAPS"),
        ascii_bits_total,
        &ascii_glyphs,
        BitmapPlane::Bw,
    );
    #[cfg(feature = "picco")]
    {
        emit_glyph_bitmaps(
            out,
            &format!("{name}_AA_LO_BITMAPS"),
            ascii_bits_total,
            &ascii_glyphs,
            BitmapPlane::AaLo,
        );
        emit_glyph_bitmaps(
            out,
            &format!("{name}_AA_HI_BITMAPS"),
            ascii_bits_total,
            &ascii_glyphs,
            BitmapPlane::AaHi,
        );
    }

    // extended unicode glyphs (sorted by codepoint)
    let mut ext_glyphs: Vec<RasterGlyph> = Vec::with_capacity(ext_codepoints.len());
    let mut ext_bits_total: usize = 0;

    for &cp in ext_codepoints {
        if let Some(ch) = char::from_u32(cp) {
            let g = rasterize_char(font, ch, px);
            ext_bits_total += g.bits.len();
            ext_glyphs.push(g);
        } else {
            ext_glyphs.push(RasterGlyph {
                advance: 0,
                offset_x: 0,
                offset_y: 0,
                width: 0,
                height: 0,
                bits: Vec::new(),
                #[cfg(feature = "picco")]
                aa_lo_bits: Vec::new(),
                #[cfg(feature = "picco")]
                aa_hi_bits: Vec::new(),
            });
        }
    }

    let ext_count = ext_codepoints.len();

    // emit extended glyph table + bitmaps
    let ext_labels: Vec<String> = ext_codepoints
        .iter()
        .map(|&cp| {
            char::from_u32(cp)
                .map(|c| format!("{:?}", c))
                .unwrap_or_else(|| format!("U+{cp:04X}"))
        })
        .collect();
    emit_glyph_table(
        out,
        &format!("{name}_EXT_GLYPHS"),
        &ext_count.to_string(),
        &ext_glyphs,
        &ext_labels,
    );
    emit_glyph_bitmaps(
        out,
        &format!("{name}_EXT_BITMAPS"),
        ext_bits_total,
        &ext_glyphs,
        BitmapPlane::Bw,
    );
    #[cfg(feature = "picco")]
    {
        emit_glyph_bitmaps(
            out,
            &format!("{name}_EXT_AA_LO_BITMAPS"),
            ext_bits_total,
            &ext_glyphs,
            BitmapPlane::AaLo,
        );
        emit_glyph_bitmaps(
            out,
            &format!("{name}_EXT_AA_HI_BITMAPS"),
            ext_bits_total,
            &ext_glyphs,
            BitmapPlane::AaHi,
        );
    }

    // BitmapFont struct

    writeln!(out, "pub static {name}: BitmapFont = BitmapFont {{").unwrap();
    writeln!(out, "    glyphs: &{name}_GLYPHS,").unwrap();
    writeln!(out, "    bitmaps: &{name}_BITMAPS,").unwrap();
    writeln!(out, "    ext_codepoints: &EXT_CODEPOINTS,").unwrap();
    writeln!(out, "    ext_glyphs: &{name}_EXT_GLYPHS,").unwrap();
    writeln!(out, "    ext_bitmaps: &{name}_EXT_BITMAPS,").unwrap();
    #[cfg(feature = "picco")]
    {
        writeln!(out, "    aa_lo_bitmaps: &{name}_AA_LO_BITMAPS,").unwrap();
        writeln!(out, "    aa_hi_bitmaps: &{name}_AA_HI_BITMAPS,").unwrap();
        writeln!(out, "    ext_aa_lo_bitmaps: &{name}_EXT_AA_LO_BITMAPS,").unwrap();
        writeln!(out, "    ext_aa_hi_bitmaps: &{name}_EXT_AA_HI_BITMAPS,").unwrap();
    }
    writeln!(out, "    line_height: {line_height},").unwrap();
    writeln!(out, "    ascent: {ascent},").unwrap();
    writeln!(out, "}};").unwrap();
    writeln!(out).unwrap();
}

fn emit_glyph_table(
    out: &mut fs::File,
    table_name: &str,
    count_expr: &str,
    glyphs: &[RasterGlyph],
    labels: &[String],
) {
    writeln!(out, "static {table_name}: [BitmapGlyph; {count_expr}] = [").unwrap();
    let mut offset: u16 = 0;
    for (i, g) in glyphs.iter().enumerate() {
        let label = labels.get(i).map(|s| s.as_str()).unwrap_or("");
        writeln!(
            out,
            "    BitmapGlyph {{ advance: {:>2}, offset_x: {:>3}, offset_y: {:>4}, width: {:>2}, height: {:>2}, bitmap_offset: {:>5} }}, // {}",
            g.advance, g.offset_x, g.offset_y, g.width, g.height, offset, label
        ).unwrap();
        offset = offset
            .checked_add(
                u16::try_from(g.bits.len()).expect("single glyph bitmap exceeds u16 length"),
            )
            .expect("font bitmap table offset overflow");
    }
    writeln!(out, "];").unwrap();
    writeln!(out).unwrap();
}

fn emit_glyph_bitmaps(
    out: &mut fs::File,
    array_name: &str,
    total: usize,
    glyphs: &[RasterGlyph],
    plane: BitmapPlane,
) {
    writeln!(out, "static {array_name}: [u8; {total}] = [").unwrap();
    emit_bitmap_bytes(out, glyphs, plane);
    writeln!(out, "];").unwrap();
    writeln!(out).unwrap();
}

fn emit_stub(out: &mut fs::File, name: &str) {
    writeln!(
        out,
        "pub static {name}: BitmapFont = BitmapFont {{\
         glyphs: &[BitmapGlyph {{ advance: 0, offset_x: 0, offset_y: 0, width: 0, height: 0, bitmap_offset: 0 }}; GLYPH_COUNT], \
         bitmaps: &[], \
         ext_codepoints: &[], \
         ext_glyphs: &[], \
         ext_bitmaps: &[], \
         #[cfg(feature = \"picco\")] aa_lo_bitmaps: &[], \
         #[cfg(feature = \"picco\")] aa_hi_bitmaps: &[], \
         #[cfg(feature = \"picco\")] ext_aa_lo_bitmaps: &[], \
         #[cfg(feature = \"picco\")] ext_aa_hi_bitmaps: &[], \
         line_height: 13, \
         ascent: 13 \
         }};"
    )
    .unwrap();
    writeln!(out).unwrap();
}

fn emit_bitmap_bytes(out: &mut fs::File, glyphs: &[RasterGlyph], plane: BitmapPlane) {
    let mut col = 0;
    for g in glyphs {
        let bits = match plane {
            BitmapPlane::Bw => &g.bits,
            #[cfg(feature = "picco")]
            BitmapPlane::AaLo => &g.aa_lo_bits,
            #[cfg(feature = "picco")]
            BitmapPlane::AaHi => &g.aa_hi_bits,
        };
        for &b in bits {
            if col == 0 {
                write!(out, "    ").unwrap();
            }
            write!(out, "0x{b:02X},").unwrap();
            col += 1;
            if col >= 16 {
                writeln!(out).unwrap();
                col = 0;
            }
        }
    }
    if col > 0 {
        writeln!(out).unwrap();
    }
}
