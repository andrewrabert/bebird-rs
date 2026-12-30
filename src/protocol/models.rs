//! Complete Bebird hardware model catalog and capability matrix extracted from
//! `BoardInfoConfig`, `MyBoardUtils`, and `BoardUtils` in `Bebird_6.4.83_APKPure.xapk`.

use crate::protocol::{BoardInfo, ProtocolFamily};

/// Product family category from `MyBoardUtils.getProductType` and `BoardUtils`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProductCategory {
    /// Standard ear otoscope (`"ot"`).
    EarOtoscope,
    /// Motorized-tweezer Note series (`"note"`: Note3, Note5, Note7).
    NoteTweezers,
    /// Oral / tooth-cleaning camera (`"tw100"`).
    ToothCleaner,
    /// W30 electric device (`66 72` / `66 73` commands).
    W30Electric,
    /// YaDang multi-care / ear-nose-throat series (`D39R`, `I35R`, `R37R`, `B31R`, `E33R`, `ES`, `ESU`, `UltraX`).
    YaDang,
    /// Specialized X0 series (`"x0"`).
    X0,
    /// Master3 series (`"master3"`).
    Master3,
}

impl ProductCategory {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::EarOtoscope => "Ear Camera",
            Self::NoteTweezers => "Note (Tweezers)",
            Self::ToothCleaner => "Oral / Tooth",
            Self::W30Electric => "W30 Electric",
            Self::YaDang => "YaDang Series",
            Self::X0 => "X0 Series",
            Self::Master3 => "Master3",
        }
    }
}

/// Static specification of a known Bebird camera model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    /// Official product ID from `BoardInfoConfig` / `MyBoardUtils.initData`.
    pub product_id: u16,
    /// Canonical product display name (e.g., `"Note5"`, `"Family-Pro18"`, `"C3/T5"`).
    pub canonical_name: &'static str,
    /// Lowercase aliases matched against `nickname` / `model` JSON fields.
    pub aliases: &'static [&'static str],
    /// Supports Protocol Family 1 (BlackBee / ML).
    pub supports_ml: bool,
    /// Supports Protocol Family 2 (BebirdTube / HF).
    pub supports_hf: bool,
    /// Sensor crop/render width from `BoardUtils.getImageWidth` (`1414`..`4472`).
    pub image_width: u16,
    /// Lighting stage type from `BoardInfoConfig.getLightType` (`1`, `2`, or `3`).
    pub light_type: u8,
    /// Product category.
    pub category: ProductCategory,
    /// Model has motorized tweezers actuator (`66 40` / `0x1054`).
    pub has_tweezers: bool,
    /// SoftAP Wi-Fi SSID uses WPA2 encryption (`BoardUtils.getIsEncryptByWifiName`).
    pub encrypted_ap: bool,
    /// Circular bitmap crop is always enabled (`ESU`, `UltraX`).
    pub always_crop_circle: bool,
    /// Circular bitmap crop is enabled when `soc == "HF616CL" && cam_chipid != "929"`.
    pub hf616cl_crop_circle: bool,
}

impl ModelSpec {
    /// Approximate megapixel tier corresponding to `BoardUtils.getImageWidth`.
    #[must_use]
    pub const fn sensor_tier_label(self) -> &'static str {
        match self.image_width {
            1414 => "2MP",
            1732 => "3MP",
            2236 => "5MP",
            2828 => "8MP",
            4472 => "20MP",
            _ => "10MP",
        }
    }

    /// Evaluates `BoardUtils.getIsCropBitmap` for this model and board info.
    #[must_use]
    pub fn should_crop_circle(self, info: Option<&BoardInfo>) -> bool {
        if self.always_crop_circle {
            return true;
        }
        if self.hf616cl_crop_circle
            && let Some(b) = info
        {
            let is_hf616cl = b.soc.as_deref() == Some("HF616CL");
            let is_929 = b.cam_chipid.as_deref() == Some("929");
            return is_hf616cl && !is_929;
        }
        false
    }

    /// Evaluates `BoardUtils.getCanAdjustLightByProduct` for this model, protocol family, and board info.
    #[must_use]
    pub fn can_adjust_light(self, family: ProtocolFamily, info: Option<&BoardInfo>) -> bool {
        let is_fw4 = info.is_some_and(BoardInfo::is_firmware_4_or_newer);
        let is_1025 = info.and_then(|b| b.firmware.as_deref()) == Some("1.0.25");
        let is_r1_fw2 = info
            .and_then(|b| b.firmware.as_deref())
            .is_some_and(|fw| compare_semver(fw, "2.0.0").is_ge());

        match family {
            ProtocolFamily::Ml => matches!(self.product_id, 10 | 13 | 20 | 22 | 27 | 48),
            ProtocolFamily::Hf => match self.product_id {
                11 | 13 | 27 => true,
                10 => is_r1_fw2,
                20 | 22 | 48 | 38..=43 | 45..=47 | 49 => is_fw4 || is_1025,
                _ => is_1025,
            },
        }
    }
}

/// Complete catalog of all 38 registered Bebird models from `BoardInfoConfig` & `MyBoardUtils`.
pub const MODEL_CATALOG: &[ModelSpec] = &[
    ModelSpec {
        product_id: 1,
        canonical_name: "M9",
        aliases: &["m9", "m9 pro", "m9pro"],
        supports_ml: true,
        supports_hf: true,
        image_width: 1732,
        light_type: 1,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 2,
        canonical_name: "X7 Pro",
        aliases: &["x7 pro", "x7pro"],
        supports_ml: true,
        supports_hf: false,
        image_width: 1732,
        light_type: 1,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 3,
        canonical_name: "X7/X17",
        aliases: &["x7", "x17", "x7/x17"],
        supports_ml: true,
        supports_hf: true,
        image_width: 1732,
        light_type: 1,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 4,
        canonical_name: "C3/T5",
        aliases: &["c3", "t5", "c3/t5"],
        supports_ml: true,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 5,
        canonical_name: "C3 Pro/T5 Pro",
        aliases: &["c3 pro", "c3pro", "t5 pro", "t5pro", "c3 pro/t5 pro"],
        supports_ml: true,
        supports_hf: false,
        image_width: 1732,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 6,
        canonical_name: "A2/B2",
        aliases: &["a2", "b2", "a2/b2"],
        supports_ml: true,
        supports_hf: false,
        image_width: 2236,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 7,
        canonical_name: "K10",
        aliases: &["k10"],
        supports_ml: true,
        supports_hf: false,
        image_width: 1732,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 8,
        canonical_name: "B1",
        aliases: &["b1"],
        supports_ml: true,
        supports_hf: false,
        image_width: 1414,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 9,
        canonical_name: "BB1",
        aliases: &["bb1"],
        supports_ml: true,
        supports_hf: false,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 10,
        canonical_name: "R1",
        aliases: &["r1"],
        supports_ml: true,
        supports_hf: true,
        image_width: 2828,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 11,
        canonical_name: "R3",
        aliases: &["r3"],
        supports_ml: true,
        supports_hf: true,
        image_width: 2828,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 12,
        canonical_name: "R5",
        aliases: &["r5"],
        supports_ml: true,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 13,
        canonical_name: "Note3",
        aliases: &["note3", "n3"],
        supports_ml: true,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::NoteTweezers,
        has_tweezers: true,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 14,
        canonical_name: "Mate8",
        aliases: &["mate8"],
        supports_ml: true,
        supports_hf: false,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 15,
        canonical_name: "S5",
        aliases: &["s5"],
        supports_ml: true,
        supports_hf: false,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 16,
        canonical_name: "D3",
        aliases: &["d3", "d3 pro", "d3pro"],
        supports_ml: true,
        supports_hf: true,
        image_width: 3162,
        light_type: 3,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 17,
        canonical_name: "B3",
        aliases: &["b3"],
        supports_ml: true,
        supports_hf: false,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 18,
        canonical_name: "T15",
        aliases: &["t15"],
        supports_ml: true,
        supports_hf: true,
        image_width: 2236,
        light_type: 1,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 19,
        canonical_name: "S7",
        aliases: &["s7"],
        supports_ml: true,
        supports_hf: false,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 20,
        canonical_name: "E3",
        aliases: &["e3"],
        supports_ml: true,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: true,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 21,
        canonical_name: "P30",
        aliases: &["p30"],
        supports_ml: true,
        supports_hf: true,
        image_width: 2236,
        light_type: 1,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 22,
        canonical_name: "W3",
        aliases: &["w3"],
        supports_ml: true,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: true,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 23,
        canonical_name: "X3",
        aliases: &["x3"],
        supports_ml: true,
        supports_hf: true,
        image_width: 2828,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 27,
        canonical_name: "Note5",
        aliases: &["note5"],
        supports_ml: true,
        supports_hf: true,
        image_width: 3162,
        light_type: 1,
        category: ProductCategory::NoteTweezers,
        has_tweezers: true,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 28,
        canonical_name: "X0",
        aliases: &["x0"],
        supports_ml: true,
        supports_hf: true,
        image_width: 2236,
        light_type: 1,
        category: ProductCategory::X0,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 29,
        canonical_name: "X1",
        aliases: &["x1"],
        supports_ml: true,
        supports_hf: true,
        image_width: 1732,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 30,
        canonical_name: "TW100",
        aliases: &["tw100"],
        supports_ml: true,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::ToothCleaner,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 31,
        canonical_name: "Q3",
        aliases: &["q3"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 32,
        canonical_name: "Note7",
        aliases: &["note7"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::NoteTweezers,
        has_tweezers: true,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 33,
        canonical_name: "Master3",
        aliases: &["master3"],
        supports_ml: true,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::Master3,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 34,
        canonical_name: "Home 30S",
        aliases: &["home 30s", "home30s"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 35,
        canonical_name: "K3",
        aliases: &["k3"],
        supports_ml: true,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 36,
        canonical_name: "T3",
        aliases: &["t3"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 37,
        canonical_name: "W30",
        aliases: &["w30"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::W30Electric,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 38,
        canonical_name: "D39R",
        aliases: &["d39r"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::YaDang,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 39,
        canonical_name: "I35R",
        aliases: &["i35r"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::YaDang,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 40,
        canonical_name: "R37R",
        aliases: &["r37r"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::YaDang,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 41,
        canonical_name: "B31R",
        aliases: &["b31r"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::YaDang,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 42,
        canonical_name: "E33R",
        aliases: &["e33r"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::YaDang,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 43,
        canonical_name: "ES",
        aliases: &["es"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::YaDang,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: true,
    },
    ModelSpec {
        product_id: 44,
        canonical_name: "ESU",
        aliases: &["esu"],
        supports_ml: false,
        supports_hf: true,
        image_width: 4472,
        light_type: 2,
        category: ProductCategory::YaDang,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: true,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 45,
        canonical_name: "Elite14",
        aliases: &["elite14"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: true,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 46,
        canonical_name: "UltraX",
        aliases: &["ultrax"],
        supports_ml: false,
        supports_hf: true,
        image_width: 4472,
        light_type: 2,
        category: ProductCategory::YaDang,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: true,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 47,
        canonical_name: "Max22",
        aliases: &["max22"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: true,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 49,
        canonical_name: "Elite14W",
        aliases: &["elite14w"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: true,
        always_crop_circle: false,
        hf616cl_crop_circle: false,
    },
    ModelSpec {
        product_id: 50,
        canonical_name: "ESP",
        aliases: &["esp"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: false,
        always_crop_circle: false,
        hf616cl_crop_circle: true,
    },
    ModelSpec {
        product_id: 51,
        canonical_name: "Family-Pro18",
        aliases: &["family-pro18", "pro18"],
        supports_ml: false,
        supports_hf: true,
        image_width: 3162,
        light_type: 2,
        category: ProductCategory::EarOtoscope,
        has_tweezers: false,
        encrypted_ap: true,
        always_crop_circle: false,
        hf616cl_crop_circle: true,
    },
];

/// Looks up a model specification by official `BoardInfoConfig` product ID.
#[must_use]
pub fn model_by_id(product_id: u16) -> Option<&'static ModelSpec> {
    let normalized = if product_id == 48 { 22 } else { product_id };
    MODEL_CATALOG.iter().find(|m| m.product_id == normalized)
}

/// Looks up a model specification from a raw `nickname` or `model` string, matching
/// `MyBoardUtils.getHfProductByModel`, `getMlProductIdByModel`, and `BoardUtils` predicates.
#[must_use]
pub fn model_by_name(raw: &str) -> Option<&'static ModelSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();

    // Substring rules from BoardUtils (getIsNote3 / getIsNote5 / getIsHome30)
    if lower.contains("note3") || lower == "n3" {
        return model_by_id(13);
    }
    if lower.contains("note5") {
        return model_by_id(27);
    }
    if lower.contains("home 30s") || compact == "home30s" {
        return model_by_id(34);
    }
    if compact == "elite14w" {
        return model_by_id(49);
    }
    if compact == "elite14" {
        return model_by_id(45);
    }

    for spec in MODEL_CATALOG {
        if spec.canonical_name.eq_ignore_ascii_case(trimmed) {
            return Some(spec);
        }
        for &alias in spec.aliases {
            if alias == lower || alias == compact {
                return Some(spec);
            }
        }
    }
    None
}

/// Resolves a model from ML `GetRemoteVersion` (`0x1002`) numeric prefix (`MyBoardUtils.setMlProductId`).
#[must_use]
pub fn model_by_ml_remote_version(version: i32) -> Option<&'static ModelSpec> {
    if version <= 0 {
        return None;
    }
    let s = version.to_string();
    let pid = if s.starts_with("718") {
        13
    } else if s.starts_with("724") {
        10
    } else if s.starts_with("725") {
        11
    } else if s.starts_with("728") {
        14
    } else if s.starts_with("762") {
        18
    } else if s.starts_with("754") {
        21
    } else if s.starts_with("760") {
        16
    } else if s.starts_with("755") {
        20
    } else if s.starts_with("3083") {
        8
    } else if s.starts_with("73") {
        4
    } else {
        return None;
    };
    model_by_id(pid)
}

/// Identifies the camera's `ModelSpec` from Board Info JSON (`nickname` preferred over `model`,
/// matching `BoardUtils.getModelNameByJson`) and/or ML `GetRemoteVersion` (`0x1002`).
#[must_use]
pub fn identify_model(
    info: Option<&BoardInfo>,
    ml_remote_version: Option<i32>,
) -> Option<&'static ModelSpec> {
    if let Some(b) = info {
        if let Some(nick) = b.nickname.as_deref()
            && let Some(spec) = model_by_name(nick)
        {
            return Some(spec);
        }
        if let Some(model) = b.model.as_deref()
            && let Some(spec) = model_by_name(model)
        {
            return Some(spec);
        }
    }
    if let Some(ver) = ml_remote_version
        && let Some(spec) = model_by_ml_remote_version(ver)
    {
        return Some(spec);
    }
    None
}

/// Evaluates `BoardUtils.getIsEncryptByWifiName` to check whether a Bebird AP SSID requires WPA2.
#[must_use]
pub fn is_encrypted_wifi_ssid(ssid: &str) -> bool {
    if ssid.is_empty() {
        return false;
    }
    if ssid.contains("Family-Pro18") {
        return true;
    }
    let token = ssid
        .split('-')
        .nth(1)
        .filter(|s| !s.is_empty())
        .or_else(|| ssid.split('_').nth(1))
        .unwrap_or("");
    if token.is_empty() {
        return false;
    }
    let compact: String = token.chars().filter(|c| !c.is_whitespace()).collect();
    matches!(
        compact.to_ascii_lowercase().as_str(),
        "w3" | "e3" | "se" | "elite14" | "elite14w" | "max22"
    )
}

/// Dotted numeric version comparison (`BoardUtils.compareVersion`).
#[must_use]
pub fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    let pa: Vec<u32> = a.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    let pb: Vec<u32> = b.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    let len = pa.len().max(pb.len());
    for i in 0..len {
        let va = pa.get(i).copied().unwrap_or(0);
        let vb = pb.get(i).copied().unwrap_or(0);
        match va.cmp(&vb) {
            std::cmp::Ordering::Equal => {}
            ord => return ord,
        }
    }
    std::cmp::Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_hf_and_ml_aliases() {
        assert_eq!(model_by_name("n3").map(|m| m.product_id), Some(13));
        assert_eq!(model_by_name("Note5 Pro").map(|m| m.product_id), Some(27));
        assert_eq!(model_by_name("Pro18").map(|m| m.product_id), Some(51));
        assert_eq!(model_by_name("home 30s").map(|m| m.product_id), Some(34));
        assert_eq!(model_by_name("Elite 14").map(|m| m.product_id), Some(45));
        assert_eq!(model_by_name("M9 Pro").map(|m| m.product_id), Some(1));
        assert_eq!(model_by_name("D3Pro").map(|m| m.product_id), Some(16));
        assert_eq!(model_by_name("UltraX").map(|m| m.image_width), Some(4472));
        assert_eq!(
            model_by_ml_remote_version(71801).map(|m| m.product_id),
            Some(13)
        );
        assert_eq!(
            model_by_ml_remote_version(72405).map(|m| m.product_id),
            Some(10)
        );
        assert_eq!(
            model_by_ml_remote_version(30831).map(|m| m.product_id),
            Some(8)
        );
    }

    #[test]
    fn checks_encrypted_ssids_and_crop_rules() {
        assert!(is_encrypted_wifi_ssid("bebird-Family-Pro18-A1B2"));
        assert!(is_encrypted_wifi_ssid("bebird-Max22-1234"));
        assert!(is_encrypted_wifi_ssid("bebird_W3_9999"));
        assert!(!is_encrypted_wifi_ssid("bebird-R1-ABCD"));

        let es = model_by_id(43).unwrap();
        let hf616_0 = BoardInfo {
            soc: Some("HF616CL".into()),
            cam_chipid: Some("0".into()),
            ..Default::default()
        };
        let hf616_929 = BoardInfo {
            soc: Some("HF616CL".into()),
            cam_chipid: Some("929".into()),
            ..Default::default()
        };
        assert!(es.should_crop_circle(Some(&hf616_0)));
        assert!(!es.should_crop_circle(Some(&hf616_929)));
    }
}
