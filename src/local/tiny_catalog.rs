//! Catalog of TinyASR quantized INT4 runtime packs and helper files hosted
//! under `TelegramMessenger/TinyASR` on Hugging Face (Apache 2.0).
//!
//! Every download is pinned to an exact `.gz` byte size and SHA-256 checksum
//! verified against both Hugging Face LFS metadata and `checkpoints/manifest.json`.

pub const TINY_PREFIX: &str = "tiny:";
pub const HF_BASE: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models";

/// Returns `true` if a `settings.local_model` id refers to a TinyASR pack.
pub fn is_tiny_id(id: &str) -> bool {
    id.starts_with(TINY_PREFIX)
}

/// Strips the `"tiny:"` prefix from a `settings.local_model` id.
pub fn strip_prefix(id: &str) -> Option<&str> {
    id.strip_prefix(TINY_PREFIX)
}

/// Formats a TinyASR pack id as a `settings.local_model` value (`"tiny:<id>"`).
pub fn model_key(id: &str) -> String {
    format!("{}{}", TINY_PREFIX, id)
}

/// Small companion model used by TinyASR (`tinylid`, `silero_vad`, `tinypar`).
#[derive(Debug, Clone, Copy)]
pub struct TinyHelperSpec {
    pub id: &'static str,
    /// Filename on Hugging Face under `models/` (gzipped)
    pub file: &'static str,
    /// Unpacked filename under `%LOCALAPPDATA%\com.typr.app\local\tinyasr\`
    pub unpacked: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

impl TinyHelperSpec {
    pub fn url(&self) -> String {
        format!("{}/{}", HF_BASE, self.file)
    }
}

pub const SILERO_VAD: TinyHelperSpec = TinyHelperSpec {
    id: "silero_vad",
    file: "silero_vad.onnx.gz",
    unpacked: "silero_vad.onnx",
    size: 1_936_861,
    sha256: "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
};

pub const TINYLID: TinyHelperSpec = TinyHelperSpec {
    id: "tinylid",
    file: "tinylid.bin.gz",
    unpacked: "tinylid.bin",
    size: 3_877_996,
    sha256: "40237963d6012b31ac8a62a3efe887f0a1a1a07ed6dd99bf0b3e48b739029876",
};

pub const TINYPAR: TinyHelperSpec = TinyHelperSpec {
    id: "tinypar",
    file: "tinypar.tpar.gz",
    unpacked: "tinypar.tpar",
    size: 714_826,
    sha256: "cc84c450dd4e4fd84932e09f1e4154cced22ce2026a2e949d26ceeca072a4d50",
};

pub const HELPERS: &[TinyHelperSpec] = &[SILERO_VAD, TINYLID, TINYPAR];

pub fn helper(id: &str) -> Option<&'static TinyHelperSpec> {
    HELPERS.iter().find(|h| h.id == id)
}

/// One downloadable TinyASR language pack (`.tzf.gz`).
#[derive(Debug, Clone, Copy)]
pub struct TinyPackSpec {
    pub id: &'static str,
    pub file: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    /// ISO codes accepted by `tinyasr::one_lang` / `tinylid`
    pub codes: &'static [&'static str],
    pub name_ru: &'static str,
    pub name_en: &'static str,
    /// Additional lowercase search terms (RU, EN, native scripts, ISO codes)
    pub keywords: &'static str,
}

impl TinyPackSpec {
    pub fn url(&self) -> String {
        format!("{}/{}", HF_BASE, self.file)
    }

    pub fn unpacked_name(&self) -> String {
        format!("{}.tzf", self.id)
    }

    pub fn display_name<'a>(&self, lang: &str) -> &'a str {
        if lang == "ru" {
            self.name_ru
        } else {
            self.name_en
        }
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        self.id.to_lowercase().contains(&q)
            || self.name_ru.to_lowercase().contains(&q)
            || self.name_en.to_lowercase().contains(&q)
            || self.keywords.contains(&q)
    }

    pub fn contains_code(&self, code: &str) -> bool {
        let target = code.trim().to_ascii_lowercase();
        let base = target.split(['-', '_']).next().unwrap_or(&target);
        self.codes.iter().any(|c| {
            let c_low = c.to_ascii_lowercase();
            let c_base = c_low.split(['-', '_']).next().unwrap_or(&c_low);
            c_low == target || c_base == base
        })
    }
}

pub const PACKS: &[TinyPackSpec] = &[
    TinyPackSpec {
        id: "en-ru-uk",
        file: "en-ru-uk.tzf.gz",
        size: 33_400_935,
        sha256: "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53",
        codes: &["en", "ru", "uk"],
        name_ru: "Английский, русский, украинский",
        name_en: "English, Russian, Ukrainian",
        keywords: "english russian ukrainian английский русский украинский мова en ru uk",
    },
    TinyPackSpec {
        id: "en-es-it-pt",
        file: "en-es-it-pt.tzf.gz",
        size: 32_201_841,
        sha256: "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20",
        codes: &["en", "es", "it", "pt"],
        name_ru: "Английский, испанский, итальянский, португальский",
        name_en: "English, Spanish, Italian, Portuguese",
        keywords: "english spanish italian portuguese espanol italiano portugues en es it pt английский испанский итальянский португальский",
    },
    TinyPackSpec {
        id: "fr-de",
        file: "fr-de.tzf.gz",
        size: 32_274_593,
        sha256: "bad824503ae2250abab9004e36e863746e540209e01200a2294314e185a6b226",
        codes: &["fr", "de"],
        name_ru: "Французский, немецкий",
        name_en: "French, German",
        keywords: "french german francais deutsch fr de французский немецкий",
    },
    TinyPackSpec {
        id: "pl-cs-sk",
        file: "pl-cs-sk.tzf.gz",
        size: 31_813_763,
        sha256: "66ecf9a7b787e9dc77e8b1eb56357e38f309101ea8c531825b34961f8da891fd",
        codes: &["pl", "cs", "sk"],
        name_ru: "Польский, чешский, словацкий",
        name_en: "Polish, Czech, Slovak",
        keywords: "polish czech slovak polski cesky slovensky pl cs sk польский чешский словацкий",
    },
    TinyPackSpec {
        id: "bg-sr-hr-bs-sl-mk",
        file: "bg-sr-hr-bs-sl-mk.tzf.gz",
        size: 36_792_910,
        sha256: "5a0818f88129b4ca15a6e5684901329a056661d9b8b8025d69ac8bb242d9d189",
        codes: &["bg", "sr", "hr", "bs", "sl", "mk"],
        name_ru: "Болгарский, сербский, хорватский, боснийский, словенский, македонский",
        name_en: "Bulgarian, Serbian, Croatian, Bosnian, Slovenian, Macedonian",
        keywords: "bulgarian serbian croatian bosnian slovenian macedonian cyrillic latin bg sr hr bs sl mk болгарский сербский хорватский боснийский словенский македонский",
    },
    TinyPackSpec {
        id: "nl-sv-no-da-is-af",
        file: "nl-sv-no-da-is-af.tzf.gz",
        size: 38_278_216,
        sha256: "f3953e13b986071c11fc333ae6d9ca973fc0a67e9364fb5203e4ac7082e8d234",
        codes: &["nl", "sv", "no", "nb", "nn", "da", "is", "af"],
        name_ru: "Нидерландский, шведский, норвежский, датский, исландский, африкаанс",
        name_en: "Dutch, Swedish, Norwegian, Danish, Icelandic, Afrikaans",
        keywords: "dutch swedish norwegian bokmal nynorsk danish icelandic afrikaans nl sv no nb nn da is af голландский нидерландский шведский норвежский датский исландский африкаанс",
    },
    TinyPackSpec {
        id: "hu-fi-et",
        file: "hu-fi-et.tzf.gz",
        size: 37_774_766,
        sha256: "1a9748a89206e1dd0d34111d36e9c26e6ce81118da9258287601adcaaebca353",
        codes: &["hu", "fi", "et"],
        name_ru: "Венгерский, финский, эстонский",
        name_en: "Hungarian, Finnish, Estonian",
        keywords: "hungarian finnish estonian magyar suomi eesti hu fi et венгерский финский эстонский",
    },
    TinyPackSpec {
        id: "ro-sq",
        file: "ro-sq.tzf.gz",
        size: 36_809_390,
        sha256: "3ded1e7a2330cf38ebabbf1521d90f91ab6f3c32fbf01be009910fc190546d91",
        codes: &["ro", "sq"],
        name_ru: "Румынский, албанский",
        name_en: "Romanian, Albanian",
        keywords: "romanian albanian romana shqip ro sq румынский албанский",
    },
    TinyPackSpec {
        id: "lt-lv",
        file: "lt-lv.tzf.gz",
        size: 36_807_639,
        sha256: "908d833e27a77289c20ff114b9567e45836d33eb7b79af037df649906b7d6991",
        codes: &["lt", "lv"],
        name_ru: "Литовский, латышский",
        name_en: "Lithuanian, Latvian",
        keywords: "lithuanian latvian lietuviu latviesu lt lv литовский латышский",
    },
    TinyPackSpec {
        id: "el",
        file: "el.tzf.gz",
        size: 35_845_004,
        sha256: "d3f8672c1908d2bcc34c92ee33b32ea89deea0c0e94559b923d5b4a7f3cc2361",
        codes: &["el"],
        name_ru: "Греческий",
        name_en: "Greek",
        keywords: "greek ellinika el греческий",
    },
    TinyPackSpec {
        id: "be",
        file: "be.tzf.gz",
        size: 36_771_925,
        sha256: "550c75a2e67f7d9a8f9a294a30d174ea3d4e6823035ce7905581f034c406f744",
        codes: &["be"],
        name_ru: "Белорусский",
        name_en: "Belarusian",
        keywords: "belarusian беларуская be белорусский",
    },
    TinyPackSpec {
        id: "tr-az",
        file: "tr-az.tzf.gz",
        size: 31_313_496,
        sha256: "8c24de3262e4615cb0734a32be7ebf9e48eaddf60d9a9bfd4f95d16bb0691a78",
        codes: &["tr", "az"],
        name_ru: "Турецкий, азербайджанский",
        name_en: "Turkish, Azerbaijani",
        keywords: "turkish azerbaijani turkce azerbaycan tr az турецкий азербайджанский",
    },
    TinyPackSpec {
        id: "ka-hy",
        file: "ka-hy.tzf.gz",
        size: 36_813_389,
        sha256: "28977ea8f4dae34968e1bc8f717dc8c34773fdbad97e5991c4fa369e22e5d73b",
        codes: &["ka", "hy"],
        name_ru: "Грузинский, армянский",
        name_en: "Georgian, Armenian",
        keywords: "georgian armenian kartuli hayeren ka hy грузинский армянский",
    },
    TinyPackSpec {
        id: "kk-ky",
        file: "kk-ky.tzf.gz",
        size: 37_766_858,
        sha256: "9af0bc3bb49824d7c5e02a9f81118b19d5d8984af75479a8ab18e8e0ccc7bd12",
        codes: &["kk", "ky"],
        name_ru: "Казахский, киргизский",
        name_en: "Kazakh, Kyrgyz",
        keywords: "kazakh kyrgyz қазақша кыргызча kk ky казахский киргизский кыргызский",
    },
    TinyPackSpec {
        id: "uz",
        file: "uz.tzf.gz",
        size: 34_192_838,
        sha256: "28593eb4d94907077162a508c3953913e25ee1ae7e1c49888812e86e4a955546",
        codes: &["uz"],
        name_ru: "Узбекский",
        name_en: "Uzbek",
        keywords: "uzbek ozbek latin cyrillic uz узбекский",
    },
    TinyPackSpec {
        id: "tg",
        file: "tg.tzf.gz",
        size: 36_742_394,
        sha256: "362f72d70df36b7c7dfeb78b440165d2c3035468dcb39eed0997aa371ebe2f69",
        codes: &["tg"],
        name_ru: "Таджикский",
        name_en: "Tajik",
        keywords: "tajik тоҷикӣ tg таджикский",
    },
    TinyPackSpec {
        id: "tk",
        file: "tk.tzf.gz",
        size: 36_778_359,
        sha256: "17c8a03f92f6a80f3d20536fea81b685b8fe801f7b2226c767cf0f27fb27c967",
        codes: &["tk"],
        name_ru: "Туркменский",
        name_en: "Turkmen",
        keywords: "turkmen turkmence tk туркменский",
    },
    TinyPackSpec {
        id: "tt-ba",
        file: "tt-ba.tzf.gz",
        size: 37_754_681,
        sha256: "3417ec872ce7cd9fff0935534a01d788d05b66d5c3e1b6c84f2b46d020442052",
        codes: &["tt", "ba"],
        name_ru: "Татарский, башкирский",
        name_en: "Tatar, Bashkir",
        keywords: "tatar bashkir татар башкорт tt ba татарский башкирский",
    },
    TinyPackSpec {
        id: "mn",
        file: "mn.tzf.gz",
        size: 36_715_471,
        sha256: "4ad0c074a4996f2e7de27a96504b5967fb53dc218b1c701c7c7b34d87f50f295",
        codes: &["mn"],
        name_ru: "Монгольский",
        name_en: "Mongolian",
        keywords: "mongolian монгол mn монгольский",
    },
    TinyPackSpec {
        id: "ar",
        file: "ar.tzf.gz",
        size: 31_288_180,
        sha256: "ab77dcb6a17fd2b4b0d0ecf1534f6b1147ab28dbabcd6e5a4c4340bdd5eeb4e3",
        codes: &["ar"],
        name_ru: "Арабский",
        name_en: "Arabic",
        keywords: "arabic العربية ar арабский",
    },
    TinyPackSpec {
        id: "he",
        file: "he.tzf.gz",
        size: 37_799_563,
        sha256: "dcda824d137c690816796803af6dfccaab82beb3a1d9387e446803b12aa2d365",
        codes: &["he"],
        name_ru: "Иврит",
        name_en: "Hebrew",
        keywords: "hebrew עברית he иврит",
    },
    TinyPackSpec {
        id: "fa",
        file: "fa.tzf.gz",
        size: 35_815_690,
        sha256: "88dce8f9af55e337f325834222808017fe5764a35e5a8ac52375b4779808e71f",
        codes: &["fa"],
        name_ru: "Персидский",
        name_en: "Persian",
        keywords: "persian farsi فارسی fa персидский фарси",
    },
    TinyPackSpec {
        id: "en-fa",
        file: "en-fa.tzf.gz",
        size: 30_111_631,
        sha256: "026ec5da9f9eede7619f2c18e1fe2766a389dd6368f998572d2edc7cb9e36411",
        codes: &["en", "fa"],
        name_ru: "Английский, персидский",
        name_en: "English, Persian",
        keywords: "english persian farsi en fa английский персидский фарси",
    },
    TinyPackSpec {
        id: "ku",
        file: "ku.tzf.gz",
        size: 36_787_158,
        sha256: "142e1985f19571e75761fecd7d40d27d67f6c21090e4245cdebbb28205b08ae8",
        codes: &["ku"],
        name_ru: "Курдский",
        name_en: "Kurdish",
        keywords: "kurdish kurmanji sorani ku курдский",
    },
    TinyPackSpec {
        id: "am",
        file: "am.tzf.gz",
        size: 36_730_123,
        sha256: "51a75b6df8bdc1b1d220015c5a9849499dfe63b8e1c59b7e9d4fa5777f6bb827",
        codes: &["am"],
        name_ru: "Амхарский",
        name_en: "Amharic",
        keywords: "amharic አማርኛ am амхарский",
    },
    TinyPackSpec {
        id: "zh",
        file: "zh.tzf.gz",
        size: 37_248_428,
        sha256: "533cd1ccf30fc6f4e0308dfa81f80f0323bacc51a927c1850a24e7a8e176bb59",
        codes: &["zh"],
        name_ru: "Китайский",
        name_en: "Chinese",
        keywords: "chinese mandarin simplified traditional 中文 zh китайский",
    },
    TinyPackSpec {
        id: "yue",
        file: "yue.tzf.gz",
        size: 39_728_127,
        sha256: "8e7cce5aed5c546930259bb7f0eb5073b72194c2a403775b5b30e00c32fec29e",
        codes: &["yue"],
        name_ru: "Кантонский",
        name_en: "Cantonese",
        keywords: "cantonese 粵語 yue кантонский",
    },
    TinyPackSpec {
        id: "ja",
        file: "ja.tzf.gz",
        size: 38_764_152,
        sha256: "a45ae9ceefd835f445129186d305162ee40a2c7603b2c8bd762e4a51cbb303d7",
        codes: &["ja"],
        name_ru: "Японский",
        name_en: "Japanese",
        keywords: "japanese kanji kana hiragana katakana 日本語 ja японский",
    },
    TinyPackSpec {
        id: "ko",
        file: "ko.tzf.gz",
        size: 37_771_646,
        sha256: "90628502ceb88b0d06f7d47a0d01f2a2c5be7ff5df940050c8a58837396a24f0",
        codes: &["ko"],
        name_ru: "Корейский",
        name_en: "Korean",
        keywords: "korean 한국어 ko корейский",
    },
    TinyPackSpec {
        id: "vi",
        file: "vi.tzf.gz",
        size: 36_794_068,
        sha256: "57435cb0ccc03aabd571b15fe550dcb5474f7abc75d4e7f541aaa7d5cf6d25fe",
        codes: &["vi"],
        name_ru: "Вьетнамский",
        name_en: "Vietnamese",
        keywords: "vietnamese tieng viet vi вьетнамский",
    },
    TinyPackSpec {
        id: "th-lo",
        file: "th-lo.tzf.gz",
        size: 36_804_870,
        sha256: "0293cfe94a3a344c308365e348570427d6436f7bcc737da961d69eedc4c2b7d8",
        codes: &["th", "lo"],
        name_ru: "Тайский, лаосский",
        name_en: "Thai, Lao",
        keywords: "thai lao ไทย ລາວ th lo тайский лаосский",
    },
    TinyPackSpec {
        id: "id-ms",
        file: "id-ms.tzf.gz",
        size: 31_307_736,
        sha256: "5f4dc3a9a59b4ffbac3dfcef3cbd487c1859cb3967f38c1400e7a85230ae7eac",
        codes: &["id", "ms"],
        name_ru: "Индонезийский, малайский",
        name_en: "Indonesian, Malay",
        keywords: "indonesian malay bahasa id ms индонезийский малайский",
    },
    TinyPackSpec {
        id: "my",
        file: "my.tzf.gz",
        size: 35_838_550,
        sha256: "d0deec7b8c745e5f66424c3b98e745d300b0c5f881372a040216dfcbdffda7ce",
        codes: &["my"],
        name_ru: "Бирманский",
        name_en: "Burmese",
        keywords: "burmese myanmar my бирманский мьянманский",
    },
    TinyPackSpec {
        id: "en-km",
        file: "en-km.tzf.gz",
        size: 30_127_841,
        sha256: "3c967ecf85208ef859f8610084df306b844f01a82f072aeda1413f960774d590",
        codes: &["en", "km"],
        name_ru: "Английский, кхмерский",
        name_en: "English, Khmer",
        keywords: "english khmer cambodian en km английский кхмерский",
    },
    TinyPackSpec {
        id: "hi-mr-ur",
        file: "hi-mr-ur.tzf.gz",
        size: 31_845_582,
        sha256: "e3e961db0dfb0fc7508b70015280a1e7aae97d5a458840ca08b7d475e59a94ed",
        codes: &["hi", "mr", "ur"],
        name_ru: "Хинди, маратхи, урду",
        name_en: "Hindi, Marathi, Urdu",
        keywords: "hindi marathi urdu hi mr ur хинди маратхи урду",
    },
    TinyPackSpec {
        id: "bn",
        file: "bn.tzf.gz",
        size: 35_834_382,
        sha256: "acf676cdf33b97072f83224a5af7af105f1a4d86d7e448b6a4afc5d387cba791",
        codes: &["bn"],
        name_ru: "Бенгальский",
        name_en: "Bengali",
        keywords: "bengali bangla বাংলা bn бенгальский",
    },
    TinyPackSpec {
        id: "gu-bn-pa-si-or-as",
        file: "gu-bn-pa-si-or-as.tzf.gz",
        size: 38_290_793,
        sha256: "5199fb8981ed019731d7baa1b078043607814b9c10ee76f0ef741a4583d9c83d",
        codes: &["gu", "bn", "pa", "si", "or", "as"],
        name_ru: "Гуджарати, бенгальский, панджаби, сингальский, одия, ассамский",
        name_en: "Gujarati, Bengali, Punjabi, Sinhala, Odia, Assamese",
        keywords: "gujarati bengali punjabi sinhala odia assamese gu bn pa si or as гуджарати бенгальский панджаби сингальский одия ассамский",
    },
    TinyPackSpec {
        id: "ta-te-kn-ml",
        file: "ta-te-kn-ml.tzf.gz",
        size: 38_749_394,
        sha256: "650a602c38c3472f0edc7aed79419fa059dc1b8887dc2e49e2333503add04853",
        codes: &["ta", "te", "kn", "ml"],
        name_ru: "Тамильский, телугу, каннада, малаялам",
        name_en: "Tamil, Telugu, Kannada, Malayalam",
        keywords: "tamil telugu kannada malayalam ta te kn ml тамильский телугу каннада малаялам",
    },
];

pub fn pack(id: &str) -> Option<&'static TinyPackSpec> {
    PACKS.iter().find(|p| p.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn test_catalog_count_and_uniqueness() {
        assert_eq!(PACKS.len(), 38);
        let ids: HashSet<&str> = PACKS.iter().map(|p| p.id).collect();
        assert_eq!(ids.len(), PACKS.len());
    }

    #[test]
    fn test_checksums_and_sizes() {
        let total: u64 = PACKS.iter().map(|p| p.size).sum();
        assert_eq!(total, 1_354_486_382);
        for sha in PACKS.iter().map(|p| p.sha256).chain(HELPERS.iter().map(|h| h.sha256)) {
            assert_eq!(sha.len(), 64);
            assert!(sha.chars().all(|c| c.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn test_urls_and_matching() {
        assert_eq!(
            pack("en-ru-uk").unwrap().url(),
            "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/en-ru-uk.tzf.gz"
        );
        assert!(pack("kk-ky").unwrap().matches_query("казах"));
        assert!(pack("en-ru-uk").unwrap().contains_code("ru"));
        assert!(!pack("en-ru-uk").unwrap().contains_code("de"));
        assert_eq!(strip_prefix(&model_key("fr-de")), Some("fr-de"));
    }
}
