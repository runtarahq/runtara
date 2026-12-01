//! Utility agent — country codes — as a WebAssembly component.
//!
//! Capability metadata travels through `#[capability_input]` / `#[capability]`
//! annotations on the same Rust types and functions that the wasm cdylib's
//! `invoke` dispatcher calls into. The workspace binary
//! `runtara-agent-bundle-emit` reads these macro-emitted `&'static` statics on
//! the host architecture and writes `runtara_agent_utils.meta.json` next to
//! the `.wasm` — the JSON is a build artifact, never hand-edited.
//!
//! What the language does itself is not here: arithmetic and `runtara.math`,
//! `runtara.time` for dates, and the journaled `wf/now`, `wf/rand*` and
//! `wf/delay` for the clock, randomness and waiting.

use runtara_agent_macro::{CapabilityInput, capability};
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Country Name to ISO Code Input")]
pub struct CountryNameToIsoCodeInput {
    #[field(
        display_name = "Country Name",
        description = "The full country name or commonly used alternative",
        example = "United States"
    )]
    pub country_name: String,

    #[field(
        display_name = "Code Type",
        description = "The type of ISO code to return (alpha2 or alpha3)",
        example = "alpha2",
        default = "alpha2"
    )]
    #[serde(default = "default_code_type")]
    pub code_type: String,
}

fn default_code_type() -> String {
    "alpha2".to_string()
}

#[capability(
    module = "utils",
    module_display_name = "Utils",
    module_description = "Utility operations: country codes.",
    display_name = "Country to ISO Code",
    description = "Convert country name to ISO code"
)]
pub fn country_name_to_iso_code(input: CountryNameToIsoCodeInput) -> Result<String, String> {
    if input.country_name.trim().is_empty() {
        return Err("Country name cannot be null or empty".to_string());
    }

    let code_type = input.code_type.trim().to_lowercase();
    if code_type != "alpha2" && code_type != "alpha3" {
        return Err("Code type must be 'alpha2' or 'alpha3'".to_string());
    }

    find_country_code(&input.country_name, &code_type)
}

fn find_country_code(country_name: &str, code_type: &str) -> Result<String, String> {
    let mappings = initialize_country_mappings();
    let normalized_input = normalize_country_name(country_name);

    for (name, codes) in &mappings {
        if normalize_country_name(name) == normalized_input {
            return Ok(if code_type == "alpha2" {
                codes[0].to_string()
            } else {
                codes[1].to_string()
            });
        }
    }

    for codes in mappings.values() {
        for alt_name in codes.iter().skip(2) {
            if normalize_country_name(alt_name) == normalized_input {
                return Ok(if code_type == "alpha2" {
                    codes[0].to_string()
                } else {
                    codes[1].to_string()
                });
            }
        }
    }

    let threshold = std::cmp::max(3, country_name.len() / 4);
    let mut best_match: Option<(&str, &Vec<&str>)> = None;
    let mut min_distance = usize::MAX;

    for (name, codes) in &mappings {
        let distance = levenshtein_distance(&normalized_input, &normalize_country_name(name));
        if distance < min_distance && distance <= threshold {
            min_distance = distance;
            best_match = Some((name, codes));
        }

        for alt_name in codes.iter().skip(2) {
            let distance =
                levenshtein_distance(&normalized_input, &normalize_country_name(alt_name));
            if distance < min_distance && distance <= threshold {
                min_distance = distance;
                best_match = Some((name, codes));
            }
        }
    }

    if let Some((_name, codes)) = best_match {
        return Ok(if code_type == "alpha2" {
            codes[0].to_string()
        } else {
            codes[1].to_string()
        });
    }

    Err(format!("Country not found: {}", country_name))
}

fn normalize_country_name(name: &str) -> String {
    name.to_lowercase()
        .trim()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn levenshtein_distance(s1: &str, s2: &str) -> usize {
    let len1 = s1.len();
    let len2 = s2.len();
    let mut matrix = vec![vec![0usize; len2 + 1]; len1 + 1];

    for (i, row) in matrix.iter_mut().enumerate().take(len1 + 1) {
        row[0] = i;
    }
    for (j, cell) in matrix[0].iter_mut().enumerate().take(len2 + 1) {
        *cell = j;
    }

    let s1_chars: Vec<char> = s1.chars().collect();
    let s2_chars: Vec<char> = s2.chars().collect();

    for i in 1..=len1 {
        for j in 1..=len2 {
            let cost = if s1_chars[i - 1] == s2_chars[j - 1] {
                0
            } else {
                1
            };
            matrix[i][j] = std::cmp::min(
                std::cmp::min(matrix[i - 1][j] + 1, matrix[i][j - 1] + 1),
                matrix[i - 1][j - 1] + cost,
            );
        }
    }

    matrix[len1][len2]
}

fn initialize_country_mappings() -> HashMap<&'static str, Vec<&'static str>> {
    let mut mappings = HashMap::new();

    // Format: Country Name -> [alpha2, alpha3, alternative names...]
    mappings.insert("Afghanistan", vec!["AF", "AFG"]);
    mappings.insert("Albania", vec!["AL", "ALB"]);
    mappings.insert("Algeria", vec!["DZ", "DZA"]);
    mappings.insert("Andorra", vec!["AD", "AND"]);
    mappings.insert("Angola", vec!["AO", "AGO"]);
    mappings.insert("Argentina", vec!["AR", "ARG"]);
    mappings.insert("Armenia", vec!["AM", "ARM"]);
    mappings.insert("Australia", vec!["AU", "AUS"]);
    mappings.insert("Austria", vec!["AT", "AUT"]);
    mappings.insert("Azerbaijan", vec!["AZ", "AZE"]);
    mappings.insert("Bahamas", vec!["BS", "BHS", "The Bahamas"]);
    mappings.insert("Bahrain", vec!["BH", "BHR"]);
    mappings.insert("Bangladesh", vec!["BD", "BGD"]);
    mappings.insert("Barbados", vec!["BB", "BRB"]);
    mappings.insert("Belarus", vec!["BY", "BLR"]);
    mappings.insert("Belgium", vec!["BE", "BEL"]);
    mappings.insert("Belize", vec!["BZ", "BLZ"]);
    mappings.insert("Benin", vec!["BJ", "BEN"]);
    mappings.insert("Bhutan", vec!["BT", "BTN"]);
    mappings.insert("Bolivia", vec!["BO", "BOL"]);
    mappings.insert(
        "Bosnia and Herzegovina",
        vec!["BA", "BIH", "Bosnia", "Herzegovina"],
    );
    mappings.insert("Botswana", vec!["BW", "BWA"]);
    mappings.insert("Brazil", vec!["BR", "BRA", "Brasil"]);
    mappings.insert("Brunei", vec!["BN", "BRN", "Brunei Darussalam"]);
    mappings.insert("Bulgaria", vec!["BG", "BGR"]);
    mappings.insert("Burkina Faso", vec!["BF", "BFA"]);
    mappings.insert("Burundi", vec!["BI", "BDI"]);
    mappings.insert("Cambodia", vec!["KH", "KHM"]);
    mappings.insert("Cameroon", vec!["CM", "CMR"]);
    mappings.insert("Canada", vec!["CA", "CAN"]);
    mappings.insert("Cape Verde", vec!["CV", "CPV", "Cabo Verde"]);
    mappings.insert("Central African Republic", vec!["CF", "CAF"]);
    mappings.insert("Chad", vec!["TD", "TCD"]);
    mappings.insert("Chile", vec!["CL", "CHL"]);
    mappings.insert(
        "China",
        vec!["CN", "CHN", "People's Republic of China", "PRC"],
    );
    mappings.insert("Colombia", vec!["CO", "COL"]);
    mappings.insert("Comoros", vec!["KM", "COM"]);
    mappings.insert("Congo", vec!["CG", "COG", "Republic of the Congo"]);
    mappings.insert(
        "Congo Democratic Republic",
        vec!["CD", "COD", "DRC", "Democratic Republic of the Congo"],
    );
    mappings.insert("Costa Rica", vec!["CR", "CRI"]);
    mappings.insert("Croatia", vec!["HR", "HRV"]);
    mappings.insert("Cuba", vec!["CU", "CUB"]);
    mappings.insert("Cyprus", vec!["CY", "CYP"]);
    mappings.insert("Czech Republic", vec!["CZ", "CZE", "Czechia"]);
    mappings.insert("Denmark", vec!["DK", "DNK"]);
    mappings.insert("Djibouti", vec!["DJ", "DJI"]);
    mappings.insert("Dominica", vec!["DM", "DMA"]);
    mappings.insert("Dominican Republic", vec!["DO", "DOM"]);
    mappings.insert("Ecuador", vec!["EC", "ECU"]);
    mappings.insert("Egypt", vec!["EG", "EGY"]);
    mappings.insert("El Salvador", vec!["SV", "SLV"]);
    mappings.insert("Equatorial Guinea", vec!["GQ", "GNQ"]);
    mappings.insert("Eritrea", vec!["ER", "ERI"]);
    mappings.insert("Estonia", vec!["EE", "EST"]);
    mappings.insert("Eswatini", vec!["SZ", "SWZ", "Swaziland"]);
    mappings.insert("Ethiopia", vec!["ET", "ETH"]);
    mappings.insert("Fiji", vec!["FJ", "FJI"]);
    mappings.insert("Finland", vec!["FI", "FIN"]);
    mappings.insert("France", vec!["FR", "FRA"]);
    mappings.insert("Gabon", vec!["GA", "GAB"]);
    mappings.insert("Gambia", vec!["GM", "GMB", "The Gambia"]);
    mappings.insert("Georgia", vec!["GE", "GEO"]);
    mappings.insert("Germany", vec!["DE", "DEU", "Deutschland"]);
    mappings.insert("Ghana", vec!["GH", "GHA"]);
    mappings.insert("Greece", vec!["GR", "GRC"]);
    mappings.insert("Grenada", vec!["GD", "GRD"]);
    mappings.insert("Guatemala", vec!["GT", "GTM"]);
    mappings.insert("Guinea", vec!["GN", "GIN"]);
    mappings.insert("Guinea-Bissau", vec!["GW", "GNB"]);
    mappings.insert("Guyana", vec!["GY", "GUY"]);
    mappings.insert("Haiti", vec!["HT", "HTI"]);
    mappings.insert("Honduras", vec!["HN", "HND"]);
    mappings.insert("Hungary", vec!["HU", "HUN"]);
    mappings.insert("Iceland", vec!["IS", "ISL"]);
    mappings.insert("India", vec!["IN", "IND"]);
    mappings.insert("Indonesia", vec!["ID", "IDN"]);
    mappings.insert("Iran", vec!["IR", "IRN", "Islamic Republic of Iran"]);
    mappings.insert("Iraq", vec!["IQ", "IRQ"]);
    mappings.insert("Ireland", vec!["IE", "IRL", "Republic of Ireland"]);
    mappings.insert("Israel", vec!["IL", "ISR"]);
    mappings.insert("Italy", vec!["IT", "ITA", "Italia"]);
    mappings.insert("Ivory Coast", vec!["CI", "CIV", "Cote d'Ivoire"]);
    mappings.insert("Jamaica", vec!["JM", "JAM"]);
    mappings.insert("Japan", vec!["JP", "JPN"]);
    mappings.insert("Jordan", vec!["JO", "JOR"]);
    mappings.insert("Kazakhstan", vec!["KZ", "KAZ"]);
    mappings.insert("Kenya", vec!["KE", "KEN"]);
    mappings.insert("Kiribati", vec!["KI", "KIR"]);
    mappings.insert("Kuwait", vec!["KW", "KWT"]);
    mappings.insert("Kyrgyzstan", vec!["KG", "KGZ"]);
    mappings.insert("Laos", vec!["LA", "LAO"]);
    mappings.insert("Latvia", vec!["LV", "LVA"]);
    mappings.insert("Lebanon", vec!["LB", "LBN"]);
    mappings.insert("Lesotho", vec!["LS", "LSO"]);
    mappings.insert("Liberia", vec!["LR", "LBR"]);
    mappings.insert("Libya", vec!["LY", "LBY"]);
    mappings.insert("Liechtenstein", vec!["LI", "LIE"]);
    mappings.insert("Lithuania", vec!["LT", "LTU"]);
    mappings.insert("Luxembourg", vec!["LU", "LUX"]);
    mappings.insert("Madagascar", vec!["MG", "MDG"]);
    mappings.insert("Malawi", vec!["MW", "MWI"]);
    mappings.insert("Malaysia", vec!["MY", "MYS"]);
    mappings.insert("Maldives", vec!["MV", "MDV"]);
    mappings.insert("Mali", vec!["ML", "MLI"]);
    mappings.insert("Malta", vec!["MT", "MLT"]);
    mappings.insert("Marshall Islands", vec!["MH", "MHL"]);
    mappings.insert("Mauritania", vec!["MR", "MRT"]);
    mappings.insert("Mauritius", vec!["MU", "MUS"]);
    mappings.insert("Mexico", vec!["MX", "MEX"]);
    mappings.insert("Micronesia", vec!["FM", "FSM"]);
    mappings.insert("Moldova", vec!["MD", "MDA", "Republic of Moldova"]);
    mappings.insert("Monaco", vec!["MC", "MCO"]);
    mappings.insert("Mongolia", vec!["MN", "MNG"]);
    mappings.insert("Montenegro", vec!["ME", "MNE"]);
    mappings.insert("Morocco", vec!["MA", "MAR"]);
    mappings.insert("Mozambique", vec!["MZ", "MOZ"]);
    mappings.insert("Myanmar", vec!["MM", "MMR", "Burma"]);
    mappings.insert("Namibia", vec!["NA", "NAM"]);
    mappings.insert("Nauru", vec!["NR", "NRU"]);
    mappings.insert("Nepal", vec!["NP", "NPL"]);
    mappings.insert("Netherlands", vec!["NL", "NLD", "Holland"]);
    mappings.insert("New Zealand", vec!["NZ", "NZL"]);
    mappings.insert("Nicaragua", vec!["NI", "NIC"]);
    mappings.insert("Niger", vec!["NE", "NER"]);
    mappings.insert("Nigeria", vec!["NG", "NGA"]);
    mappings.insert("North Korea", vec!["KP", "PRK", "DPRK"]);
    mappings.insert("North Macedonia", vec!["MK", "MKD", "Macedonia"]);
    mappings.insert("Norway", vec!["NO", "NOR"]);
    mappings.insert("Oman", vec!["OM", "OMN"]);
    mappings.insert("Pakistan", vec!["PK", "PAK"]);
    mappings.insert("Palau", vec!["PW", "PLW"]);
    mappings.insert("Palestine", vec!["PS", "PSE", "Palestinian Territory"]);
    mappings.insert("Panama", vec!["PA", "PAN"]);
    mappings.insert("Papua New Guinea", vec!["PG", "PNG"]);
    mappings.insert("Paraguay", vec!["PY", "PRY"]);
    mappings.insert("Peru", vec!["PE", "PER"]);
    mappings.insert("Philippines", vec!["PH", "PHL"]);
    mappings.insert("Poland", vec!["PL", "POL"]);
    mappings.insert("Portugal", vec!["PT", "PRT"]);
    mappings.insert("Qatar", vec!["QA", "QAT"]);
    mappings.insert("Romania", vec!["RO", "ROU"]);
    mappings.insert("Russia", vec!["RU", "RUS", "Russian Federation"]);
    mappings.insert("Rwanda", vec!["RW", "RWA"]);
    mappings.insert("Saint Kitts and Nevis", vec!["KN", "KNA"]);
    mappings.insert("Saint Lucia", vec!["LC", "LCA"]);
    mappings.insert("Saint Vincent and the Grenadines", vec!["VC", "VCT"]);
    mappings.insert("Samoa", vec!["WS", "WSM"]);
    mappings.insert("San Marino", vec!["SM", "SMR"]);
    mappings.insert("Sao Tome and Principe", vec!["ST", "STP"]);
    mappings.insert("Saudi Arabia", vec!["SA", "SAU", "KSA"]);
    mappings.insert("Senegal", vec!["SN", "SEN"]);
    mappings.insert("Serbia", vec!["RS", "SRB"]);
    mappings.insert("Seychelles", vec!["SC", "SYC"]);
    mappings.insert("Sierra Leone", vec!["SL", "SLE"]);
    mappings.insert("Singapore", vec!["SG", "SGP"]);
    mappings.insert("Slovakia", vec!["SK", "SVK"]);
    mappings.insert("Slovenia", vec!["SI", "SVN"]);
    mappings.insert("Solomon Islands", vec!["SB", "SLB"]);
    mappings.insert("Somalia", vec!["SO", "SOM"]);
    mappings.insert("South Africa", vec!["ZA", "ZAF"]);
    mappings.insert("South Korea", vec!["KR", "KOR", "Republic of Korea"]);
    mappings.insert("South Sudan", vec!["SS", "SSD"]);
    mappings.insert("Spain", vec!["ES", "ESP"]);
    mappings.insert("Sri Lanka", vec!["LK", "LKA"]);
    mappings.insert("Sudan", vec!["SD", "SDN"]);
    mappings.insert("Suriname", vec!["SR", "SUR"]);
    mappings.insert("Sweden", vec!["SE", "SWE"]);
    mappings.insert("Switzerland", vec!["CH", "CHE"]);
    mappings.insert("Syria", vec!["SY", "SYR", "Syrian Arab Republic"]);
    mappings.insert("Taiwan", vec!["TW", "TWN", "Republic of China"]);
    mappings.insert("Tajikistan", vec!["TJ", "TJK"]);
    mappings.insert("Tanzania", vec!["TZ", "TZA"]);
    mappings.insert("Thailand", vec!["TH", "THA"]);
    mappings.insert("Timor-Leste", vec!["TL", "TLS", "East Timor"]);
    mappings.insert("Togo", vec!["TG", "TGO"]);
    mappings.insert("Tonga", vec!["TO", "TON"]);
    mappings.insert("Trinidad and Tobago", vec!["TT", "TTO"]);
    mappings.insert("Tunisia", vec!["TN", "TUN"]);
    mappings.insert("Turkey", vec!["TR", "TUR"]);
    mappings.insert("Turkmenistan", vec!["TM", "TKM"]);
    mappings.insert("Tuvalu", vec!["TV", "TUV"]);
    mappings.insert("Uganda", vec!["UG", "UGA"]);
    mappings.insert("Ukraine", vec!["UA", "UKR"]);
    mappings.insert("United Arab Emirates", vec!["AE", "ARE", "UAE"]);
    mappings.insert("United Kingdom", vec!["GB", "GBR", "UK", "Britain"]);
    mappings.insert(
        "United States",
        vec!["US", "USA", "United States of America", "America"],
    );
    mappings.insert("Uruguay", vec!["UY", "URY"]);
    mappings.insert("Uzbekistan", vec!["UZ", "UZB"]);
    mappings.insert("Vanuatu", vec!["VU", "VUT"]);
    mappings.insert("Vatican City", vec!["VA", "VAT", "Holy See"]);
    mappings.insert("Venezuela", vec!["VE", "VEN"]);
    mappings.insert("Vietnam", vec!["VN", "VNM"]);
    mappings.insert("Yemen", vec!["YE", "YEM"]);
    mappings.insert("Zambia", vec!["ZM", "ZMB"]);
    mappings.insert("Zimbabwe", vec!["ZW", "ZWE"]);

    mappings
}

/// Build the canonical `AgentInfo` for this agent by walking the macro-emitted
/// `&'static` statics. The workspace `runtara-agent-bundle-emit` binary calls
/// this on the host architecture and writes the JSON to disk; the wasm binary
/// itself never executes this code, so we cfg-gate it out to keep the
/// component small.
#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };

    let caps: &[&'static CapabilityMeta] = &[&__CAPABILITY_META_COUNTRY_NAME_TO_ISO_CODE];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [(
        "CountryNameToIsoCodeInput",
        &__INPUT_META_CountryNameToIsoCodeInput as &InputTypeMeta,
    )]
    .into_iter()
    .collect();
    // The capability returns a String; `capability_to_api` handles primitives.
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = HashMap::new();

    let capabilities = caps
        .iter()
        .map(|cap| {
            capability_to_api_with_types(
                cap,
                input_types.get(cap.input_type).copied(),
                output_types.get(cap.output_type).copied(),
                &output_types,
            )
        })
        .collect();

    AgentInfo {
        id: "utils".into(),
        name: "Utils".into(),
        description: "Utility operations: country codes.".into(),
        has_side_effects: false,
        supports_connections: false,
        integration_ids: vec![],
        capabilities,
    }
}

runtara_agent_macro::agent_component!(agent = "utils", capabilities = [country_name_to_iso_code],);

#[cfg(test)]
mod tests {
    use super::*;

    fn code(name: &str, kind: &str) -> Result<String, String> {
        country_name_to_iso_code(CountryNameToIsoCodeInput {
            country_name: name.to_string(),
            code_type: kind.to_string(),
        })
    }

    #[test]
    fn country_names_resolve_to_iso_codes() {
        assert_eq!(code("Poland", "alpha2").unwrap(), "PL");
        assert_eq!(code("poland", "alpha3").unwrap(), "POL");
        assert!(code("", "alpha2").is_err());
        assert!(code("Poland", "alpha4").is_err());
    }
}
