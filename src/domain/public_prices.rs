//! Public price lists: the Azure Retail Prices API for Azure OpenAI, and the
//! AWS Price List for Bedrock.
//!
//! Both price products, not models: a meter or usage type prices one
//! dimension of one product, deployment type and region. On-demand and
//! batch token prices are kept, a batch price as the product's batch item
//! ([`BATCH_ITEM_SUFFIX`]); fine-tuning, provisioned and priority capacity
//! are not what the gateway bills. The meters of one product are
//! grouped into an item with a stable name, restated per million tokens,
//! and recorded without a model: an organization maps a deployment to the
//! item that prices it. A product whose meters disagree is left out rather
//! than guessed at.
//!
//! Bedrock publishes two offers. `AmazonBedrock` prices Amazon's own models
//! by usage type (`USE1-NovaPro-input-tokens`); `AmazonBedrockFoundationModels`
//! prices partner models (Anthropic, Cohere, Writer, …) under the name the
//! Bedrock model listing gives them (`Claude Sonnet 4.6`), so automatic
//! offers can find a listed model's item by that name.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Value, value::RawValue};

use super::pricing::{
    BATCH_ITEM_SUFFIX, DimensionPrices, MAX_OBSERVATIONS, ObservationError, ObservationSet,
    ObservedPrice, PerTokens, PriceAmount, PriceDimension,
};

/// Most regions read from the AWS region index.
pub const MAX_AWS_REGIONS: usize = 64;
/// The source both Bedrock offers are recorded under.
pub const AWS_PRICE_LIST_SOURCE: &str = "aws-price-list:bedrock";
/// Appended to a foundation model's item for global cross-region usage.
pub const AWS_GLOBAL_SUFFIX: &str = " · global";
/// Appended to a foundation model's item for the tier above its standard
/// context length.
pub const AWS_LONG_CONTEXT_SUFFIX: &str = " · long context";
/// Longest model name taken from a foundation model offer.
const MAX_AWS_MODEL_NAME: usize = 200;

/// A Bedrock offer in the AWS Price List.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AwsOffer {
    /// Amazon's own models, priced by usage type.
    Bedrock,
    /// Partner models, priced under their Bedrock model name.
    FoundationModels,
}

impl AwsOffer {
    pub const ALL: [Self; 2] = [Self::Bedrock, Self::FoundationModels];

    fn prefix(self) -> &'static str {
        match self {
            Self::Bedrock => "/offers/v1.0/aws/AmazonBedrock/",
            Self::FoundationModels => "/offers/v1.0/aws/AmazonBedrockFoundationModels/",
        }
    }

    /// The path of the offer's region index.
    pub fn region_index(self) -> String {
        format!("{}current/region_index.json", self.prefix())
    }
}

/// One page of the Azure Retail Prices API.
pub struct AzurePage {
    /// The next page's URL as the API states it; the caller checks where it
    /// points before following it.
    pub next_page: Option<String>,
}

#[derive(Deserialize)]
struct AzurePageDocument {
    #[serde(rename = "Items")]
    items: Vec<AzureMeter>,
    #[serde(rename = "NextPageLink")]
    next_page_link: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AzureMeter {
    currency_code: String,
    tier_minimum_units: f64,
    /// Kept as sent: a float would not hold every published decimal.
    retail_price: Box<RawValue>,
    #[serde(default)]
    arm_region_name: String,
    meter_name: String,
    unit_of_measure: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    effective_start_date: String,
}

/// Prices collected across pages or regions. The latest effective price of
/// each dimension wins; an item whose dimension has two different prices
/// effective at once is dropped.
#[derive(Default)]
pub struct PriceCollector {
    items: HashMap<(String, Option<String>, String), [Option<Collected>; 4]>,
}

struct Collected {
    amount: PriceAmount,
    effective: String,
    conflicting: bool,
}

impl PriceCollector {
    fn add(
        &mut self,
        item: String,
        region: Option<String>,
        currency: String,
        dimension: PriceDimension,
        amount: PriceAmount,
        effective: String,
    ) -> Result<(), ObservationError> {
        let slot = match dimension {
            PriceDimension::Input => 0,
            PriceDimension::Output => 1,
            PriceDimension::CachedInput => 2,
            PriceDimension::Other => 3,
            PriceDimension::Reasoning => return Ok(()),
        };
        let key = (item, region, currency);
        if !self.items.contains_key(&key) && self.items.len() >= MAX_OBSERVATIONS {
            return Err(ObservationError::TooMany);
        }
        let entry = &mut self.items.entry(key).or_default()[slot];
        match entry {
            Some(current) if current.effective > effective => {}
            Some(current) if current.effective == effective => {
                current.conflicting |= current.amount != amount;
            }
            _ => {
                *entry = Some(Collected {
                    amount,
                    effective,
                    conflicting: false,
                });
            }
        }
        Ok(())
    }

    /// The collected items, labelled `source_version`.
    pub fn finish(
        self,
        source_version: Option<String>,
    ) -> Result<ObservationSet, ObservationError> {
        let observations = self
            .items
            .into_iter()
            .filter(|(_, slots)| !slots.iter().flatten().any(|c| c.conflicting))
            .map(
                |((item, region, currency), [input, output, cached_input, other])| {
                    let amount = |slot: Option<Collected>| slot.map(|c| c.amount);
                    ObservedPrice {
                        item,
                        model: None,
                        region,
                        currency,
                        per_tokens: PerTokens::Million,
                        prices: DimensionPrices {
                            input: amount(input),
                            output: amount(output),
                            cached_input: amount(cached_input),
                            reasoning: None,
                            other: amount(other),
                        },
                    }
                },
            )
            .collect();
        ObservationSet::new(source_version, observations)
    }
}

/// Reads one page of Azure OpenAI meters into `collector`.
pub fn parse_azure_page(
    body: &[u8],
    collector: &mut PriceCollector,
) -> Result<AzurePage, ObservationError> {
    let document: AzurePageDocument =
        serde_json::from_slice(body).map_err(|_| ObservationError::InvalidField)?;
    for meter in document.items {
        let Some((item, dimension)) = azure_item(&meter.meter_name) else {
            continue;
        };
        let per_tokens = match meter.unit_of_measure.as_str() {
            "1" => PerTokens::One,
            "1K" => PerTokens::Thousand,
            "1M" => PerTokens::Million,
            _ => continue,
        };
        if meter.kind != "Consumption"
            || meter.tier_minimum_units != 0.0
            || !is_currency(&meter.currency_code)
        {
            continue;
        }
        let Some(amount) = plain_decimal(meter.retail_price.get())
            .and_then(|price| PriceAmount::per_million(&price, per_tokens))
        else {
            continue;
        };
        let region = Some(meter.arm_region_name).filter(|region| !region.is_empty());
        collector.add(
            item,
            region,
            meter.currency_code,
            dimension,
            amount,
            meter.effective_start_date,
        )?;
    }
    Ok(AzurePage {
        next_page: document.next_page_link.filter(|link| !link.is_empty()),
    })
}

/// The item and dimension an Azure OpenAI meter prices, e.g. `gpt 4.1 Inp
/// regnl Tokens` is the input of `gpt 4.1 · regional`, and `gpt 4.1 Inp
/// Batch glbl Tokens` the input of `gpt 4.1 · global · batch`. `None` for a
/// meter that is not an on-demand or batch token price, or whose name is
/// ambiguous.
fn azure_item(meter_name: &str) -> Option<(String, PriceDimension)> {
    let name = meter_name.strip_suffix(" Tokens")?.to_lowercase();
    let mut tokens: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter(|token| !token.is_empty())
        .collect();
    // "Data Zone" is one deployment type.
    let mut merged = Vec::with_capacity(tokens.len());
    let mut index = 0;
    while index < tokens.len() {
        if tokens[index] == "data" && tokens.get(index + 1) == Some(&"zone") {
            merged.push("datazone");
            index += 2;
        } else {
            merged.push(tokens[index]);
            index += 1;
        }
    }
    tokens = merged;
    if tokens.iter().any(|token| {
        matches!(
            *token,
            "ft" | "tuned" | "training" | "grdr" | "grader" | "dev"
        )
    }) {
        return None;
    }
    let batch = tokens.iter().filter(|token| **token == "batch").count();
    if batch > 1
        || tokens
            .iter()
            .any(|token| token.starts_with("batch") && *token != "batch")
    {
        return None;
    }
    tokens.retain(|token| *token != "batch");
    let (mut input, mut output, mut cached) = (false, false, false);
    let mut deployments = Vec::new();
    let mut rest = Vec::new();
    for token in tokens {
        match token {
            "inp" | "input" | "inpt" => input = true,
            "outp" | "output" | "opt" | "outpt" => output = true,
            "cached" | "cchd" => cached = true,
            "glbl" | "global" => deployments.push("global"),
            "regnl" | "regional" | "rgnl" | "regn" => deployments.push("regional"),
            "dzone" | "dz" | "datazone" | "dzn" => deployments.push("data zone"),
            other => rest.push(other),
        }
    }
    let dimension = match (input, output, cached) {
        (true, false, false) => PriceDimension::Input,
        (false, true, false) => PriceDimension::Output,
        (true, false, true) => PriceDimension::CachedInput,
        (false, false, false) if rest.iter().any(|token| token.contains("embedding")) => {
            PriceDimension::Input
        }
        _ => return None,
    };
    if rest.is_empty() || deployments.len() > 1 {
        return None;
    }
    let mut item = rest.join(" ");
    if let Some(deployment) = deployments.first() {
        item = format!("{item} · {deployment}");
    }
    if batch == 1 {
        item.push_str(BATCH_ITEM_SUFFIX);
    }
    Some((item, dimension))
}

#[derive(Deserialize)]
struct RegionIndexDocument {
    #[serde(rename = "publicationDate")]
    publication_date: Option<String>,
    regions: HashMap<String, RegionEntry>,
}

#[derive(Deserialize)]
struct RegionEntry {
    #[serde(rename = "currentVersionUrl")]
    current_version_url: String,
}

/// The AWS region index: its publication date, and the path of each
/// region's current offer, in order.
pub struct RegionIndex {
    pub publication_date: Option<String>,
    pub offer_paths: Vec<String>,
}

/// Reads `offer`'s region index; every path it lists must be one of that
/// offer's.
pub fn parse_aws_region_index(
    body: &[u8],
    offer: AwsOffer,
) -> Result<RegionIndex, ObservationError> {
    let document: RegionIndexDocument =
        serde_json::from_slice(body).map_err(|_| ObservationError::InvalidField)?;
    if document.regions.len() > MAX_AWS_REGIONS {
        return Err(ObservationError::TooMany);
    }
    let mut offer_paths = document
        .regions
        .into_values()
        .map(|region| {
            let path = region.current_version_url;
            let valid = path.starts_with(offer.prefix())
                && path.ends_with("/index.json")
                && !path.contains("..")
                && !path.contains("//")
                && path
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_'));
            valid.then_some(path).ok_or(ObservationError::InvalidField)
        })
        .collect::<Result<Vec<_>, _>>()?;
    offer_paths.sort();
    Ok(RegionIndex {
        publication_date: document
            .publication_date
            .filter(|date| !date.is_empty() && date.len() <= 128),
        offer_paths,
    })
}

#[derive(Deserialize)]
struct OfferDocument {
    products: HashMap<String, Product>,
    #[serde(default)]
    terms: Terms,
}

#[derive(Deserialize)]
struct Product {
    #[serde(default)]
    attributes: HashMap<String, Value>,
}

#[derive(Default, Deserialize)]
struct Terms {
    #[serde(rename = "OnDemand", default)]
    on_demand: HashMap<String, HashMap<String, Term>>,
}

#[derive(Deserialize)]
struct Term {
    #[serde(rename = "effectiveDate", default)]
    effective_date: String,
    #[serde(rename = "priceDimensions")]
    price_dimensions: HashMap<String, TermPrice>,
}

#[derive(Deserialize)]
struct TermPrice {
    unit: String,
    #[serde(rename = "beginRange")]
    begin_range: String,
    #[serde(rename = "endRange")]
    end_range: String,
    #[serde(rename = "pricePerUnit")]
    price_per_unit: HashMap<String, String>,
}

/// Reads one region's Bedrock offer into `collector`.
pub fn parse_aws_offer(
    body: &[u8],
    offer: AwsOffer,
    collector: &mut PriceCollector,
) -> Result<(), ObservationError> {
    let document: OfferDocument =
        serde_json::from_slice(body).map_err(|_| ObservationError::InvalidField)?;
    for (sku, product) in document.products {
        let attribute = |name: &str| product.attributes.get(name).and_then(Value::as_str);
        // Some Mantle products name the dimension only in `tokenType`
        // (`input_tokens_mantle`, `Cache Read Input Tokens`).
        let inference_type = attribute("inferenceType").or_else(|| {
            (offer == AwsOffer::Bedrock)
                .then(|| attribute("tokenType"))
                .flatten()
                .and_then(
                    |token_type| match token_type.to_ascii_lowercase().as_str() {
                        "input_tokens_mantle" => Some("Input tokens"),
                        "output_tokens_mantle" => Some("Output tokens"),
                        "cache read input tokens" => Some("Prompt cache read input tokens"),
                        _ => None,
                    },
                )
        });
        let dimension = match inference_type.map(str::to_lowercase).as_deref() {
            Some("input tokens") => PriceDimension::Input,
            Some("output tokens") => PriceDimension::Output,
            Some("prompt cache read input tokens") => PriceDimension::CachedInput,
            // Bedrock reports cache writes as other usage.
            Some("prompt cache write input tokens") if offer == AwsOffer::FoundationModels => {
                PriceDimension::Other
            }
            _ => continue,
        };
        let batch_feature = match attribute("feature") {
            None | Some("On-demand Inference") => false,
            Some("Batch Inference") => true,
            _ => continue,
        };
        if !matches!(
            attribute("service_tier"),
            None | Some("standard") | Some("global-standard") | Some("batch")
        ) {
            continue;
        }
        let item = attribute("usagetype")
            .and_then(|usage_type| match offer {
                AwsOffer::Bedrock => aws_item(usage_type),
                AwsOffer::FoundationModels => {
                    foundation_model_item(attribute("model")?, usage_type)
                }
            })
            .map(|item| {
                // A batch product's usage type need not say so.
                if batch_feature && !item.ends_with(BATCH_ITEM_SUFFIX) {
                    format!("{item}{BATCH_ITEM_SUFFIX}")
                } else {
                    item
                }
            });
        let (Some(item), Some(region)) = (
            item,
            attribute("regionCode").filter(|region| !region.is_empty()),
        ) else {
            continue;
        };
        // One on-demand term with one unbounded price.
        let Some(terms) = document.terms.on_demand.get(&sku) else {
            continue;
        };
        let mut prices = terms.values().flat_map(|term| {
            term.price_dimensions
                .values()
                .map(move |price| (term, price))
        });
        let (Some((term, price)), None) = (prices.next(), prices.next()) else {
            continue;
        };
        let per_tokens = match price.unit.as_str() {
            "1K tokens" => PerTokens::Thousand,
            "1M tokens" => PerTokens::Million,
            _ => continue,
        };
        if price.begin_range != "0" || price.end_range != "Inf" {
            continue;
        }
        for (currency, value) in &price.price_per_unit {
            let Some(amount) = PriceAmount::per_million(value, per_tokens) else {
                continue;
            };
            if !is_currency(currency) {
                continue;
            }
            collector.add(
                item.clone(),
                Some(region.to_owned()),
                currency.clone(),
                dimension,
                amount,
                term.effective_date.clone(),
            )?;
        }
    }
    Ok(())
}

/// Dimension phrases in a usage type, in the order they are tried at each
/// position.
const AWS_DIMENSIONS: &[&[&str]] = &[
    &["cache", "read", "input", "token", "count"],
    &["cache", "read", "input", "tokens"],
    &["cache", "read", "tokens"],
    &["input", "tokens"],
    &["output", "tokens"],
    &["cache", "read", "input"],
    &["input"],
    &["output"],
];

/// The item a usage type prices: the usage type without its region prefix
/// and dimension phrase, e.g. `USE1-NovaPro-input-tokens` prices `NovaPro`
/// and `USE1-NovaPro-input-tokens-batch` prices `NovaPro · batch`. `None`
/// unless exactly one dimension phrase follows the model.
fn aws_item(usage_type: &str) -> Option<String> {
    let (_, rest) = usage_type.split_once('-')?;
    let mut segments: Vec<&str> = rest.split('-').collect();
    let before = segments.len();
    segments.retain(|segment| !segment.eq_ignore_ascii_case("batch"));
    let batch = match before - segments.len() {
        0 => false,
        1 => true,
        _ => return None,
    };
    let item = aws_on_demand_item(&segments)?;
    Some(if batch {
        format!("{item}{BATCH_ITEM_SUFFIX}")
    } else {
        item
    })
}

fn aws_on_demand_item(segments: &[&str]) -> Option<String> {
    let mut found = None;
    let mut index = 1;
    while index < segments.len() {
        let matched = AWS_DIMENSIONS.iter().find(|phrase| {
            segments.len() - index >= phrase.len()
                && phrase
                    .iter()
                    .zip(&segments[index..])
                    .all(|(word, segment)| segment.eq_ignore_ascii_case(word))
        });
        match (matched, found) {
            (Some(phrase), None) => {
                found = Some((index, phrase.len()));
                index += phrase.len();
            }
            (Some(_), Some(_)) => return None,
            (None, _) => index += 1,
        }
    }
    let (start, length) = found?;
    let mut kept = segments[..start].to_vec();
    kept.extend_from_slice(&segments[start + length..]);
    Some(kept.join("-")).filter(|item| !item.is_empty())
}

/// The AWS Price List's own spelling of global cross-region usage for some
/// models (`Nova2.0Lite-cross-region-global`), beside [`AWS_GLOBAL_SUFFIX`].
pub const AWS_CROSS_REGION_GLOBAL_SUFFIX: &str = "-cross-region-global";

/// The AWS Price List's Bedrock item names, to find the one a listed model
/// is priced under (see `auto_offer::price_list_items`).
///
/// The price list names a model in its own spelling: its Bedrock name
/// (`Claude Sonnet 4.6`), a compact one (`NovaMicro`, `Llama3-1-70B`,
/// `Gemma-3-12B-IT`), with the vendor in front (`OpenAI GPT-5.4`), or its
/// model identifier (`zai.glm-4.7`). A model matches an item when, letters
/// and digits only and lowercased, the item equals the model's identifier
/// (without the vendor, or its `-v1:0` version), or its listing name, with
/// the vendor's name or a trailing `Instruct` on either side as the only
/// difference; failing that, an item with the listing name's words in
/// another order (`TitanEmbeddingV2-Text`). An item spelled exactly as the listing names the model wins;
/// otherwise only a match to exactly one item counts: an ambiguous one is no
/// match, and nothing else is guessed.
#[derive(Clone, Debug, Default)]
pub struct PriceListNames {
    /// Standard-tier items (no ` · ` tier, not a Mantle, latency-optimized
    /// or cross-region variant), with their compared form.
    base: Vec<(String, String)>,
    items: std::collections::HashSet<String>,
}

impl PriceListNames {
    pub fn new(items: impl IntoIterator<Item = String>) -> Self {
        let items: std::collections::HashSet<String> = items.into_iter().collect();
        let mut base: Vec<(String, String)> = items
            .iter()
            .filter(|item| {
                !item.contains(" · ")
                    && !item.ends_with(AWS_MANTLE_STANDARD_SUFFIX)
                    && !item.ends_with(AWS_MANTLE_GLOBAL_STANDARD_SUFFIX)
                    && !item.ends_with("-latency-optimized")
                    && !item.ends_with(AWS_CROSS_REGION_GLOBAL_SUFFIX)
            })
            // `Nova2.0Lite` is also `Nova 2 Lite`.
            .flat_map(|item| {
                [compared(item), compared(&without_point_zero(item))].map(|key| (key, item.clone()))
            })
            .filter(|(key, _)| key.len() >= MIN_COMPARED)
            .collect();
        base.sort();
        base.dedup();
        Self { base, items }
    }

    fn base_has(&self, item: &str) -> bool {
        self.base.iter().any(|(_, base)| base == item)
    }

    pub fn contains(&self, item: &str) -> bool {
        self.items.contains(item)
    }

    /// The one standard-tier item that prices `model` (a foundation model's
    /// identifier) listed as `name`, or `None` when none or several do.
    pub fn standard_item(&self, model: &str, name: Option<&str>) -> Option<&str> {
        // The listing's own spelling, when the price list has it, is the one.
        if let Some(name) = name.map(str::trim).filter(|name| self.base_has(name)) {
            return self.items.get(name).map(String::as_str);
        }
        let (vendor, body) = model.split_once('.').unwrap_or(("", model));
        let vendor = compared(vendor);
        let mut keys: Vec<String> = Vec::new();
        let mut add = |value: String| {
            for key in [
                value.clone(),
                value
                    .strip_prefix(vendor.as_str())
                    .unwrap_or(&value)
                    .to_owned(),
            ] {
                let trimmed = key.strip_suffix("instruct").unwrap_or(&key).to_owned();
                for key in [key, trimmed] {
                    if key.len() >= MIN_COMPARED && !keys.contains(&key) {
                        keys.push(key);
                    }
                }
            }
        };
        add(compared(model));
        add(compared(without_version(body)));
        if let Some(name) = name {
            add(compared(name));
        }
        let mut found = self.base.iter().filter(|(item_key, _)| {
            let without_vendor = item_key
                .strip_prefix(vendor.as_str())
                .filter(|_| !vendor.is_empty());
            let without_instruct = item_key.strip_suffix("instruct");
            [Some(item_key.as_str()), without_vendor, without_instruct]
                .into_iter()
                .flatten()
                .any(|candidate| keys.iter().any(|key| key == candidate))
        });
        let Some(first) = found.next() else {
            return name
                .and_then(|name| self.same_words_item(name))
                .or_else(|| self.mantle_item(model));
        };
        // Several spellings of one name are one item only if they are the same.
        found
            .all(|(_, item)| *item == first.1)
            .then_some(first.1.as_str())
    }

    /// A model the price list prices only at Bedrock's OpenAI-compatible
    /// (Mantle) endpoint, as `{model}-mantle-standard`: its standard
    /// on-demand price there, the only one AWS publishes for it. The model
    /// without its version, and with a trailing `-instruct`, are tried too.
    fn mantle_item(&self, model: &str) -> Option<&str> {
        let model = without_version(model);
        [model.to_owned(), format!("{model}-instruct")]
            .into_iter()
            .map(|model| format!("{model}{AWS_MANTLE_STANDARD_SUFFIX}"))
            .find_map(|item| self.items.get(&item).map(String::as_str))
    }

    /// The item that prices a deployment at Bedrock's OpenAI-compatible
    /// (Mantle) endpoint, and whether it only stands in for a Mantle price:
    ///
    /// 1. `{model}-mantle-standard`, as the price list names it;
    /// 2. the one Mantle item whose model is spelled the same in letters and
    ///    digits (`zai.glm-5` is `zai.glm5-mantle-standard`), or the model
    ///    without its version or with `-instruct`;
    /// 3. failing those, the model's Bedrock (Converse) price, which AWS
    ///    publishes where it publishes no Mantle price (OpenAI's GPT-5.x,
    ///    Claude): an estimate. A dated snapshot
    ///    (`openai.gpt-5.4-2026-03-05`) takes its model's.
    pub fn mantle_deployment_item(&self, model: &str) -> Option<(&str, bool)> {
        let exact = format!("{model}{AWS_MANTLE_STANDARD_SUFFIX}");
        if let Some(item) = self.items.get(&exact) {
            return Some((item.as_str(), false));
        }
        let wanted = [compared(model), compared(without_version(model))];
        let mut found = self.items.iter().filter(|item| {
            item.strip_suffix(AWS_MANTLE_STANDARD_SUFFIX)
                .is_some_and(|name| wanted.contains(&compared(name)))
        });
        if let Some(first) = found.next() {
            return found.next().is_none().then_some((first.as_str(), false));
        }
        if let Some(item) = self.mantle_item(model) {
            return Some((item, false));
        }
        let undated = without_date(model);
        self.standard_item(undated, None)
            .filter(|item| !item.ends_with(AWS_MANTLE_STANDARD_SUFFIX))
            .map(|item| (item, true))
    }

    /// The one standard-tier item whose words are the listing name's, in
    /// any order and case, a plural as its singular: `Titan Text Embeddings
    /// V2` is `TitanEmbeddingV2-Text`. `None` when none or several are.
    fn same_words_item(&self, name: &str) -> Option<&str> {
        let wanted = words(name);
        if wanted.len() < 2 {
            return None;
        }
        let mut found = self
            .base
            .iter()
            .map(|(_, item)| item.as_str())
            .filter(|item| words(item) == wanted);
        let first = found.next()?;
        found.all(|item| item == first).then_some(first)
    }

    /// The global cross-region item of standard-tier `item`, in whichever
    /// spelling the price list uses for it.
    pub fn global_item(&self, item: &str) -> String {
        if let Some(model) = item.strip_suffix(AWS_MANTLE_STANDARD_SUFFIX) {
            return format!("{model}{AWS_MANTLE_GLOBAL_STANDARD_SUFFIX}");
        }
        let cross_region = format!("{item}{AWS_CROSS_REGION_GLOBAL_SUFFIX}");
        if self.items.contains(&cross_region) {
            cross_region
        } else {
            format!("{item}{AWS_GLOBAL_SUFFIX}")
        }
    }
}

/// The price list's item for a model's standard tier at Bedrock's
/// OpenAI-compatible (Mantle) endpoint.
pub const AWS_MANTLE_STANDARD_SUFFIX: &str = "-mantle-standard";

/// The same at Mantle's global cross-region tier
/// (`xai.grok-4.6-mantle-global-standard`).
pub const AWS_MANTLE_GLOBAL_STANDARD_SUFFIX: &str = "-mantle-global-standard";

/// A name's words, lowercased and sorted, split at separators and where a
/// capital follows a lowercase letter (`TitanEmbeddingV2-Text` is `titan`,
/// `embedding`, `v2`, `text`), each plural (`embeddings`) as its singular.
fn words(name: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut previous: Option<char> = None;
    for c in name.chars() {
        let split = !c.is_ascii_alphanumeric()
            || (c.is_ascii_uppercase() && previous.is_some_and(|p| p.is_ascii_lowercase()));
        if split && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
        if c.is_ascii_alphanumeric() {
            current.push(c.to_ascii_lowercase());
        }
        previous = Some(c);
    }
    if !current.is_empty() {
        words.push(current);
    }
    for word in &mut words {
        if word.len() > 4 && word.ends_with('s') && !word.ends_with("ss") {
            word.pop();
        }
    }
    words.sort();
    words
}

/// `2.0` written as `2`, as a listing name does: `Nova2.0Lite` is
/// `Nova2Lite`. Other decimals are kept.
fn without_point_zero(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut i = 0;
    while i < chars.len() {
        let after_digit = i > 0 && chars[i - 1].is_ascii_digit();
        let point_zero = chars[i] == '.' && chars.get(i + 1) == Some(&'0');
        // `2.0` ends there: not `2.05`, and not `1.0.1`.
        let ends = !chars
            .get(i + 2)
            .is_some_and(|next| next.is_ascii_digit() || *next == '.');
        if after_digit && point_zero && ends {
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// A model identifier without a trailing `-YYYY-MM-DD` snapshot date:
/// `openai.gpt-5.4-2026-03-05` is `openai.gpt-5.4`. A shorter date
/// (`-2507`) is kept, as part of the model.
fn without_date(model: &str) -> &str {
    let bytes = model.as_bytes();
    let n = bytes.len();
    let dated = n > 11
        && bytes[n - 11] == b'-'
        && bytes[n - 6] == b'-'
        && bytes[n - 3] == b'-'
        && [n - 10, n - 9, n - 8, n - 7, n - 5, n - 4, n - 2, n - 1]
            .iter()
            .all(|&i| bytes[i].is_ascii_digit());
    if dated { &model[..n - 11] } else { model }
}

/// Shorter compared names (`v3`) are too generic to match on.
const MIN_COMPARED: usize = 4;

/// Letters and digits only, lowercased: `Llama3-1-70B` is `llama3170b`.
fn compared(value: &str) -> String {
    value
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// A Bedrock identifier without its version: `llama3-1-70b-instruct-v1:0`
/// (and `...-v1:0:128k`) is `llama3-1-70b-instruct`, `gpt-oss-120b-1:0` is
/// `gpt-oss-120b`. A date (`-2507`) is part of the model, not a version, and
/// so is a bare numeric tail with no `:` after it: `claude-sonnet-4-6` is
/// Sonnet 4.6, not Sonnet 4.
fn without_version(id: &str) -> &str {
    let (id, versioned) = match id.split_once(':') {
        Some((head, _)) => (head, true),
        None => (id, false),
    };
    match id.rsplit_once('-') {
        Some((head, tail))
            if !head.is_empty()
                && ((versioned && tail.len() <= 2 && tail.bytes().all(|b| b.is_ascii_digit()))
                    || (tail.len() > 1
                        && tail.starts_with('v')
                        && tail[1..].bytes().all(|b| b.is_ascii_digit()))) =>
        {
            head
        }
        _ => id,
    }
}

/// The item a foundation model's usage type prices: the model's name, with
/// [`AWS_GLOBAL_SUFFIX`] for global cross-region usage and
/// [`AWS_LONG_CONTEXT_SUFFIX`] for its long-context tier, e.g.
/// `USE2-MP:USE2_InputTokenCount_Global-Units` of `Claude Sonnet 4.6` prices
/// `Claude Sonnet 4.6 · global`, and batch usage the batch item
/// (`Claude Sonnet 4.6 · batch`). `None` for flex, priority, reserved and
/// one-hour cache write usage, which the gateway does not bill.
fn foundation_model_item(model: &str, usage_type: &str) -> Option<String> {
    let model = model.trim();
    if model.is_empty() || model.len() > MAX_AWS_MODEL_NAME {
        return None;
    }
    // `{region}-MP:{region}_{usage}-Units`: what follows the second region.
    let (_, usage) = usage_type.split_once(':').unwrap_or(("", usage_type));
    let (_, usage) = usage.split_once('_')?;
    let usage = usage.to_ascii_lowercase();
    let words: Vec<&str> = usage.split(['_', '-']).collect();
    let unbilled = ["flex", "priority", "reserved", "provisionedthroughput"];
    if words.iter().any(|word| unbilled.contains(word)) || usage.contains("1h") {
        return None;
    }
    let mut item = model.to_owned();
    if words.contains(&"global") {
        item.push_str(AWS_GLOBAL_SUFFIX);
    }
    if words.windows(2).any(|pair| pair == ["long", "ctx"]) {
        item.push_str(AWS_LONG_CONTEXT_SUFFIX);
    }
    if words.contains(&"batch") {
        item.push_str(BATCH_ITEM_SUFFIX);
    }
    Some(item)
}

/// A non-negative JSON number as a plain decimal, exactly: `1.1E-05` is
/// `0.000011`. `None` for anything else, or an exponent beyond 30.
fn plain_decimal(number: &str) -> Option<String> {
    let (mantissa, exponent) = match number.find(['e', 'E']) {
        Some(at) => (&number[..at], number[at + 1..].parse::<i32>().ok()?),
        None => (number, 0),
    };
    if exponent.abs() > 30 {
        return None;
    }
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
        || (mantissa.contains('.') && fraction.is_empty())
    {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    // Where the point falls in `digits`, then padded into range.
    let point = whole.len() as i32 + exponent;
    let digits = if point <= 0 {
        format!("{}{digits}", "0".repeat((1 - point) as usize))
    } else if point as usize > digits.len() {
        format!("{digits}{}", "0".repeat(point as usize - digits.len()))
    } else {
        digits
    };
    let point = point.max(1) as usize;
    let (whole, fraction) = digits.split_at(point);
    Some(if fraction.is_empty() {
        whole.to_owned()
    } else {
        format!("{whole}.{fraction}")
    })
}

fn is_currency(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Item names as the AWS Price List publishes them (us-east-2, 2026-12).
    fn price_list() -> PriceListNames {
        PriceListNames::new(
            [
                "Claude Sonnet 4.6",
                "Claude Sonnet 4.6 · global",
                "Claude Sonnet 4.6 · long context",
                "NovaMicro",
                "NovaPro",
                "NovaPro-latency-optimized",
                "Nova2.0Lite",
                "Nova2.0Lite-cross-region-global",
                "Llama3-1-70B",
                "Llama3-1-70B-latency-optimized",
                "Gemma-3-12B-IT",
                "google.gemma-3-12b-it-mantle-standard",
                "OpenAI GPT-5.4",
                "OpenAI GPT-6 Luna",
                "OpenAI Daybreak Blue: GPT-6 Luna",
                "zai.glm-4.7",
                "zai.glm-4.7-flash",
                "zai.glm5",
                "gpt-oss-120b",
                "Qwen3Coder-30B-A3B",
                "Qwen3-235B-A22B",
                "Mistral-Large-3-675b-Instruct",
                "TwelveLabs Pegasus 1.5",
                "Voxtral-Mini-3B-2507",
            ]
            .map(str::to_owned),
        )
    }

    #[test]
    fn listed_models_find_the_price_lists_spelling_of_their_name() {
        let names = price_list();
        let item = |model: &str, name: &str| names.standard_item(model, Some(name));
        for (model, name, expected) in [
            (
                "anthropic.claude-sonnet-4-6",
                "Claude Sonnet 4.6",
                "Claude Sonnet 4.6",
            ),
            ("amazon.nova-micro-v1:0", "Nova Micro", "NovaMicro"),
            ("amazon.nova-pro-v1:0", "Nova Pro", "NovaPro"),
            (
                "meta.llama3-1-70b-instruct-v1:0",
                "Llama 3.1 70B Instruct",
                "Llama3-1-70B",
            ),
            (
                "meta.llama3-1-70b-instruct-v1:0:128k",
                "Llama 3.1 70B Instruct",
                "Llama3-1-70B",
            ),
            ("google.gemma-3-12b-it", "Gemma 3 12B IT", "Gemma-3-12B-IT"),
            ("openai.gpt-5.4", "GPT 5.4", "OpenAI GPT-5.4"),
            // The vendor's other product line is another model.
            ("openai.gpt-6-luna", "GPT-6 Luna", "OpenAI GPT-6 Luna"),
            ("zai.glm-4.7", "GLM 4.7", "zai.glm-4.7"),
            ("zai.glm-5", "GLM 5", "zai.glm5"),
            ("openai.gpt-oss-120b-1:0", "gpt-oss-120b", "gpt-oss-120b"),
            (
                "qwen.qwen3-coder-30b-a3b-v1:0",
                "Qwen3-Coder-30B-A3B-Instruct",
                "Qwen3Coder-30B-A3B",
            ),
            (
                "mistral.mistral-large-3-675b-instruct",
                "Mistral Large 3",
                "Mistral-Large-3-675b-Instruct",
            ),
            (
                "twelvelabs.pegasus-1-5-v1:0",
                "Pegasus v1.5",
                "TwelveLabs Pegasus 1.5",
            ),
            (
                "mistral.voxtral-mini-3b-2507",
                "Voxtral Mini 3B 2507",
                "Voxtral-Mini-3B-2507",
            ),
            ("amazon.nova-2-lite-v1:0", "Nova 2 Lite", "Nova2.0Lite"),
        ] {
            assert_eq!(item(model, name), Some(expected), "{model}");
        }
        // Never guessed: another version, another size, or a name the list
        // does not use is no match.
        for (model, name) in [
            ("qwen.qwen3-235b-a22b-2507-v1:0", "Qwen3 235B A22B 2507"),
            ("meta.llama3-1-8b-instruct-v1:0", "Llama 3.1 8B Instruct"),
            ("xai.grok-4.7", "Grok 4.7"),
            ("deepseek.v3-v1:0", "V3"),
        ] {
            assert_eq!(item(model, name), None, "{model}");
        }
        // Mantle, latency-optimized and cross-region items are not standard
        // tiers.
        assert_eq!(
            names.standard_item("google.gemma-3-12b-it-mantle-standard", None),
            None
        );
    }

    #[test]
    fn a_name_that_fits_two_items_prices_neither() {
        let names = PriceListNames::new(["Nova-Micro".to_owned(), "NovaMicro".to_owned()]);
        assert_eq!(
            names.standard_item("amazon.nova-micro-v1:0", Some("Nova Micro")),
            None
        );
        // Unless one of them is the listing's own spelling.
        let names =
            PriceListNames::new(["ClaudeSonnet4.6".to_owned(), "Claude Sonnet 4.6".to_owned()]);
        assert_eq!(
            names.standard_item("anthropic.claude-sonnet-4-6", Some("Claude Sonnet 4.6")),
            Some("Claude Sonnet 4.6")
        );
    }

    #[test]
    fn a_minor_version_is_part_of_the_model_not_its_version() {
        let names = PriceListNames::new([
            "Claude Sonnet 4".to_owned(),
            "Claude Sonnet 4.6".to_owned(),
            "Claude Opus 4".to_owned(),
            "Claude Opus 4.1".to_owned(),
        ]);
        assert_eq!(
            names.standard_item("anthropic.claude-sonnet-4-6", Some("Claude Sonnet 4.6")),
            Some("Claude Sonnet 4.6")
        );
        assert_eq!(
            names.standard_item(
                "anthropic.claude-opus-4-1-20250805-v1:0",
                Some("Claude Opus 4.1")
            ),
            Some("Claude Opus 4.1")
        );
        assert_eq!(
            names.standard_item(
                "anthropic.claude-sonnet-4-20250514-v1:0",
                Some("Claude Sonnet 4")
            ),
            Some("Claude Sonnet 4")
        );
        assert_eq!(without_version("claude-sonnet-4-6"), "claude-sonnet-4-6");
        assert_eq!(without_version("gpt-oss-120b-1:0"), "gpt-oss-120b");
    }

    #[test]
    fn a_model_priced_only_at_mantle_takes_that_price() {
        let names = PriceListNames::new(
            [
                "amazon.ergo-1.0-mantle-standard",
                "qwen.qwen3-next-80b-a3b-instruct-mantle-standard",
                "Gemma-3-12B-IT",
                "google.gemma-3-12b-it-mantle-standard",
            ]
            .map(str::to_owned),
        );
        assert_eq!(
            names.standard_item("amazon.ergo-1.0", Some("Ergo 1.0")),
            Some("amazon.ergo-1.0-mantle-standard")
        );
        assert_eq!(
            names.standard_item("qwen.qwen3-next-80b-a3b", Some("Qwen3 Next 80B A3B")),
            Some("qwen.qwen3-next-80b-a3b-instruct-mantle-standard")
        );
        // The standard item, when there is one, comes first.
        assert_eq!(
            names.standard_item("google.gemma-3-12b-it", Some("Gemma 3 12B IT")),
            Some("Gemma-3-12B-IT")
        );
        assert_eq!(names.standard_item("amazon.other-1.0", Some("Other")), None);
    }

    #[test]
    fn a_point_zero_version_is_spelled_either_way() {
        let names = price_list();
        assert_eq!(
            names.standard_item("amazon.nova-2-lite-v1:0", Some("Nova 2 Lite")),
            Some("Nova2.0Lite")
        );
        assert_eq!(without_point_zero("Nova2.0Lite"), "Nova2Lite");
        assert_eq!(without_point_zero("GLM 4.05"), "GLM 4.05");
        assert_eq!(without_point_zero("v1.0"), "v1");
        assert_eq!(without_point_zero("1.0.1"), "1.0.1");
        assert_eq!(without_point_zero("Écrit 2.0"), "Écrit 2");
    }

    #[test]
    fn global_usage_takes_the_price_lists_spelling() {
        let names = price_list();
        assert_eq!(
            names.global_item("Claude Sonnet 4.6"),
            "Claude Sonnet 4.6 · global"
        );
        assert_eq!(
            names.global_item("Nova2.0Lite"),
            "Nova2.0Lite-cross-region-global"
        );
        assert_eq!(
            names.global_item("xai.grok-4.6-mantle-standard"),
            "xai.grok-4.6-mantle-global-standard"
        );
    }

    #[test]
    fn a_mantle_deployment_finds_its_price_however_aws_spells_it() {
        let names = PriceListNames::new(
            [
                "qwen.qwen3-32b-mantle-standard",
                "zai.glm5-mantle-standard",
                "OpenAI GPT-5.4",
                "Claude Haiku 4.5",
            ]
            .map(str::to_owned),
        );
        // Mantle's own price, exactly or spelled otherwise.
        assert_eq!(
            names.mantle_deployment_item("qwen.qwen3-32b"),
            Some(("qwen.qwen3-32b-mantle-standard", false))
        );
        assert_eq!(
            names.mantle_deployment_item("zai.glm-5"),
            Some(("zai.glm5-mantle-standard", false))
        );
        // Else the Converse price, standing in; a dated snapshot takes its
        // model's.
        assert_eq!(
            names.mantle_deployment_item("openai.gpt-5.4"),
            Some(("OpenAI GPT-5.4", true))
        );
        assert_eq!(
            names.mantle_deployment_item("openai.gpt-5.4-2026-03-05"),
            Some(("OpenAI GPT-5.4", true))
        );
        assert_eq!(
            names.mantle_deployment_item("anthropic.claude-haiku-4-5"),
            Some(("Claude Haiku 4.5", true))
        );
        // Never guessed.
        assert_eq!(names.mantle_deployment_item("zai.glm-4.6"), None);
        assert_eq!(without_date("openai.gpt-5.4-2026-03-05"), "openai.gpt-5.4");
        assert_eq!(
            without_date("qwen.qwen3-235b-a22b-2507"),
            "qwen.qwen3-235b-a22b-2507"
        );
    }

    #[test]
    fn a_listing_name_matches_its_words_in_any_order() {
        let names = PriceListNames::new(
            [
                "TitanEmbeddingV2-Text",
                "TitanEmbeddingV2-Image",
                "Titan Text Express",
                "Embed Text Turbo",
                "Turbo-TextEmbed",
            ]
            .map(str::to_owned),
        );
        assert_eq!(
            names.standard_item(
                "amazon.titan-embed-text-v2:0",
                Some("Titan Text Embeddings V2")
            ),
            Some("TitanEmbeddingV2-Text")
        );
        // Words are compared whole: no item has exactly these.
        assert_eq!(
            names.standard_item("amazon.titan-embed-v2:0", Some("Titan Embeddings V2")),
            None
        );
        // Two items with the same words are ambiguous.
        assert_eq!(
            names.standard_item("acme.turbo", Some("Text Embed Turbo")),
            None
        );
        assert_eq!(
            words("TitanEmbeddingV2-Text"),
            ["embedding", "text", "titan", "v2"]
        );
        assert_eq!(words("Glass Class"), ["class", "glass"]);
    }

    #[test]
    fn json_numbers_become_plain_decimals() {
        for (number, decimal) in [
            ("0.0025", "0.0025"),
            ("10", "10"),
            ("1.1E-05", "0.000011"),
            ("25e-1", "2.5"),
            ("2.5e+2", "250"),
            ("0.00000000000000000012", "0.00000000000000000012"),
        ] {
            assert_eq!(plain_decimal(number).as_deref(), Some(decimal), "{number}");
        }
        for number in ["-1", "1.", ".5", "1e", "1e99", "\"1\"", "null", ""] {
            assert_eq!(plain_decimal(number), None, "{number}");
        }
    }

    #[test]
    fn azure_meters_group_into_items() {
        for (meter, item, dimension) in [
            (
                "gpt 4.1 Inp regnl Tokens",
                "gpt 4.1 · regional",
                PriceDimension::Input,
            ),
            (
                "gpt 4.1 Outp glbl Tokens",
                "gpt 4.1 · global",
                PriceDimension::Output,
            ),
            (
                "gpt 4.1 cached Inp Data Zone Tokens",
                "gpt 4.1 · data zone",
                PriceDimension::CachedInput,
            ),
            (
                "o3-mini-0131-Input-Global Tokens",
                "o3 mini 0131 · global",
                PriceDimension::Input,
            ),
            (
                "text-embedding-3-large Tokens",
                "text embedding 3 large",
                PriceDimension::Input,
            ),
            (
                "gpt 4.1 Inp Batch glbl Tokens",
                "gpt 4.1 · global · batch",
                PriceDimension::Input,
            ),
            (
                "gpt-4o-mini-0718-Batch-Outp-Data Zone Tokens",
                "gpt 4o mini 0718 · data zone · batch",
                PriceDimension::Output,
            ),
        ] {
            assert_eq!(
                azure_item(meter),
                Some((item.to_owned(), dimension)),
                "{meter}"
            );
        }
        for meter in [
            "gpt 4.1 Inp Batch Batch glbl Tokens",
            "gpt 4.1 Inp Batched glbl Tokens",
            "gpt 4.1 FT Inp regnl Tokens",
            "az davinci 002 fine tuned Inp Tokens",
            "gpt 4.1 Training Tokens",
            "gpt 4.1 Inp Outp glbl Tokens",
            "gpt 4.1 cached Outp glbl Tokens",
            "gpt 4.1 Inp glbl regnl Tokens",
            "Inp glbl Tokens",
            "Code-Interpreter-global Session",
            "gpt 4.1 glbl Tokens",
        ] {
            assert_eq!(azure_item(meter), None, "{meter}");
        }
    }

    fn azure_meter(name: &str, price: f64, unit: &str, region: &str) -> Value {
        serde_json::json!({
            "currencyCode": "USD", "tierMinimumUnits": 0.0, "retailPrice": price,
            "unitPrice": price, "armRegionName": region, "meterName": name,
            "unitOfMeasure": unit, "type": "Consumption",
            "effectiveStartDate": "2025-01-01T00:00:00Z", "productName": "Azure OpenAI",
        })
    }

    #[test]
    fn azure_pages_restate_prices_per_million() {
        let mut collector = PriceCollector::default();
        let page = serde_json::json!({
            "Items": [
                azure_meter("gpt 4o Inp glbl Tokens", 0.0025, "1K", "eastus"),
                azure_meter("gpt 4o Outp glbl Tokens", 10.0, "1M", "eastus"),
                azure_meter("gpt 4o cached Inp glbl Tokens", 0.00000125, "1", "eastus"),
                azure_meter("gpt 4o Inp glbl Tokens", 0.00275, "1K", "westeurope"),
                azure_meter("gpt 4o Inp glbl Tokens", 0.0025, "1 Hour", "eastus"),
                azure_meter("Code-Interpreter-global Session", 0.03, "1", "eastus"),
            ],
            "NextPageLink": "https://prices.azure.com/api/retail/prices?$skip=1000",
        });
        let parsed = parse_azure_page(page.to_string().as_bytes(), &mut collector).unwrap();
        assert_eq!(
            parsed.next_page.as_deref(),
            Some("https://prices.azure.com/api/retail/prices?$skip=1000")
        );
        let set = collector.finish(None).unwrap();
        assert_eq!(set.observations.len(), 2);
        let eastus = &set.observations[0];
        assert_eq!(eastus.item, "gpt 4o · global");
        assert_eq!(eastus.region.as_deref(), Some("eastus"));
        assert_eq!(eastus.model, None);
        assert_eq!(eastus.per_tokens, PerTokens::Million);
        assert_eq!(eastus.prices.input.as_ref().unwrap().as_str(), "2.5");
        assert_eq!(eastus.prices.output.as_ref().unwrap().as_str(), "10");
        assert_eq!(
            eastus.prices.cached_input.as_ref().unwrap().as_str(),
            "1.25"
        );
        assert_eq!(set.observations[1].region.as_deref(), Some("westeurope"));
        assert_eq!(set.unmapped(), 2);
        assert!(parse_azure_page(b"{}", &mut PriceCollector::default()).is_err());
    }

    #[test]
    fn disagreeing_meters_drop_the_item() {
        let mut collector = PriceCollector::default();
        let mut later = azure_meter("gpt 4o Inp glbl Tokens", 0.003, "1K", "eastus");
        later["effectiveStartDate"] = "2025-06-01T00:00:00Z".into();
        let page = serde_json::json!({ "Items": [
            // A later price replaces an earlier one.
            azure_meter("gpt 4o Inp glbl Tokens", 0.0025, "1K", "eastus"),
            later,
            // Two prices effective at once are ambiguous.
            azure_meter("gpt 4o mini Inp glbl Tokens", 0.00015, "1K", "eastus"),
            azure_meter("gpt 4o mini Inp glbl Tokens", 0.0002, "1K", "eastus"),
            azure_meter("gpt 4o mini Outp glbl Tokens", 0.0006, "1K", "eastus"),
        ]});
        parse_azure_page(page.to_string().as_bytes(), &mut collector).unwrap();
        let set = collector.finish(None).unwrap();
        assert_eq!(set.observations.len(), 1);
        assert_eq!(set.observations[0].item, "gpt 4o · global");
        assert_eq!(
            set.observations[0].prices.input.as_ref().unwrap().as_str(),
            "3"
        );
    }

    #[test]
    fn aws_usage_types_name_items() {
        for (usage_type, item) in [
            ("USE1-NovaPro-input-tokens", "NovaPro"),
            ("USE1-NovaPro-output-tokens", "NovaPro"),
            (
                "USE1-openai.gpt-oss-120b-mantle-input-tokens-standard",
                "openai.gpt-oss-120b-mantle-standard",
            ),
            (
                "USE1-Nova2.0Lite-cache-read-input-token-count-cross-region-global",
                "Nova2.0Lite-cross-region-global",
            ),
            ("EUW1-Claude3.5Sonnet-input", "Claude3.5Sonnet"),
            ("USE1-NovaPro-input-tokens-batch", "NovaPro · batch"),
        ] {
            assert_eq!(aws_item(usage_type).as_deref(), Some(item), "{usage_type}");
        }
        for usage_type in [
            "USE1-NovaPro-batch-input-tokens-batch",
            "USE1-input-tokens",
            "USE1-Model-input-output",
            "USE1-NovaPro",
            "NovaPro",
        ] {
            assert_eq!(aws_item(usage_type), None, "{usage_type}");
        }
    }

    fn aws_product(sku: &str, usage_type: &str, inference: &str, extra: Value) -> (Value, Value) {
        let mut attributes = serde_json::json!({
            "usagetype": usage_type, "inferenceType": inference, "regionCode": "us-east-1",
        });
        attributes
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        (
            serde_json::json!({ "sku": sku, "attributes": attributes }),
            serde_json::json!({ format!("{sku}.T"): {
                "effectiveDate": "2025-01-01T00:00:00Z",
                "priceDimensions": { format!("{sku}.T.P"): {
                    "unit": "1K tokens", "beginRange": "0", "endRange": "Inf",
                    "pricePerUnit": { "USD": "0.0008000000" },
                }},
            }}),
        )
    }

    #[test]
    fn aws_offers_keep_on_demand_and_batch_token_prices() {
        let none = serde_json::json!({});
        let products = [
            (
                "A",
                "USE1-NovaPro-input-tokens",
                "Input tokens",
                none.clone(),
            ),
            (
                "B",
                "USE1-NovaPro-output-tokens",
                "Output tokens",
                serde_json::json!({ "feature": "On-demand Inference" }),
            ),
            (
                "C",
                "USE1-NovaPro-cache-read-input-token-count",
                "Prompt cache read input tokens",
                none.clone(),
            ),
            (
                "D",
                "USE1-NovaPro-input-tokens-flex",
                "Input tokens",
                serde_json::json!({ "service_tier": "flex" }),
            ),
            (
                "E",
                "USE1-NovaPro-input-tokens-batch",
                "Input tokens",
                serde_json::json!({ "feature": "Batch Inference" }),
            ),
            (
                "F",
                "USE1-NovaPro-output-tokens-batch",
                "Output tokens",
                serde_json::json!({ "feature": "Batch Inference" }),
            ),
            (
                "G",
                "USE1-NovaPro-input-tokens-provisioned",
                "Input tokens",
                serde_json::json!({ "feature": "Provisioned Throughput" }),
            ),
            ("H", "USE1-NovaPro-image", "Image", none.clone()),
        ];
        let mut document = serde_json::json!({ "products": {}, "terms": { "OnDemand": {} } });
        for (sku, usage_type, inference, extra) in products {
            let (product, term) = aws_product(sku, usage_type, inference, extra);
            document["products"][sku] = product;
            document["terms"]["OnDemand"][sku] = term;
        }
        let mut collector = PriceCollector::default();
        parse_aws_offer(
            document.to_string().as_bytes(),
            AwsOffer::Bedrock,
            &mut collector,
        )
        .unwrap();
        let set = collector
            .finish(Some("2025-01-01T00:00:00Z".into()))
            .unwrap();
        assert_eq!(set.observations.len(), 2);
        let observed = &set.observations[0];
        assert_eq!(observed.item, "NovaPro");
        // Batch prices are kept, as the batch item.
        let batch = &set.observations[1];
        assert_eq!(batch.item, "NovaPro · batch");
        assert_eq!(batch.prices.input.as_ref().unwrap().as_str(), "0.8");
        assert_eq!(batch.prices.output.as_ref().unwrap().as_str(), "0.8");
        assert_eq!(batch.prices.cached_input, None);
        assert_eq!(observed.region.as_deref(), Some("us-east-1"));
        assert_eq!(observed.prices.input.as_ref().unwrap().as_str(), "0.8");
        assert_eq!(observed.prices.output.as_ref().unwrap().as_str(), "0.8");
        assert_eq!(
            observed.prices.cached_input.as_ref().unwrap().as_str(),
            "0.8"
        );
        assert_eq!(set.source_version.as_deref(), Some("2025-01-01T00:00:00Z"));
    }

    #[test]
    fn mantle_products_may_name_their_dimension_only_by_token_type() {
        let mut document = serde_json::json!({ "products": {}, "terms": { "OnDemand": {} } });
        for (sku, usage_type, token_type, tier) in [
            (
                "A",
                "USE1-xai.grok-4.6-mantle-input-tokens-standard",
                "input_tokens_mantle",
                "standard",
            ),
            (
                "B",
                "USE1-xai.grok-4.6-mantle-output-tokens-standard",
                "output_tokens_mantle",
                "standard",
            ),
            (
                "C",
                "USE1-xai.grok-4.6-mantle-cache-read-tokens-standard",
                "Cache Read Input Tokens",
                "standard",
            ),
            (
                "D",
                "USE1-xai.grok-4.6-mantle-input-tokens-global-standard",
                "input_tokens_mantle",
                "global-standard",
            ),
            (
                "E",
                "USE1-xai.grok-4.6-mantle-output-tokens-global-standard",
                "output_tokens_mantle",
                "global-standard",
            ),
            // Flex and priority tiers are not billed.
            (
                "F",
                "USE1-xai.grok-4.6-mantle-input-tokens-flex",
                "input_tokens_mantle",
                "flex",
            ),
            (
                "G",
                "USE1-xai.grok-4.6-mantle-input-tokens-global-priority",
                "input_tokens_mantle",
                "global-priority",
            ),
        ] {
            let (mut product, term) = aws_product(
                sku,
                usage_type,
                "",
                serde_json::json!({
                    "tokenType": token_type, "service_tier": tier,
                }),
            );
            product["attributes"]
                .as_object_mut()
                .unwrap()
                .remove("inferenceType");
            document["products"][sku] = product;
            document["terms"]["OnDemand"][sku] = term;
        }
        let mut collector = PriceCollector::default();
        parse_aws_offer(
            document.to_string().as_bytes(),
            AwsOffer::Bedrock,
            &mut collector,
        )
        .unwrap();
        let set = collector.finish(None).unwrap();
        let items: Vec<(&str, bool, bool, bool)> = set
            .observations
            .iter()
            .map(|o| {
                (
                    o.item.as_str(),
                    o.prices.input.is_some(),
                    o.prices.output.is_some(),
                    o.prices.cached_input.is_some(),
                )
            })
            .collect();
        assert_eq!(
            items,
            [
                ("xai.grok-4.6-mantle-global-standard", true, true, false),
                ("xai.grok-4.6-mantle-standard", true, true, true),
            ]
        );
    }

    #[test]
    fn foundation_model_usage_types_name_items() {
        let sonnet = "Claude Sonnet 4.6";
        for (usage_type, item) in [
            (
                "USE2-MP:USE2_InputTokenCount-Units",
                Some("Claude Sonnet 4.6"),
            ),
            (
                "USE2-MP:USE2_OutputTokenCount_Global-Units",
                Some("Claude Sonnet 4.6 · global"),
            ),
            (
                "USE2-MP:USE2_input_tokens_global_standard-Units",
                Some("Claude Sonnet 4.6 · global"),
            ),
            (
                "USE2-MP:USE2_input_tokens_long_ctx_standard-Units",
                Some("Claude Sonnet 4.6 · long context"),
            ),
            (
                "USE2-MP:USE2_cache_read_tokens_long_ctx_global_standard-Units",
                Some("Claude Sonnet 4.6 · global · long context"),
            ),
            (
                "USE2-MP:USE2_CacheWriteInputTokenCount-Units",
                Some("Claude Sonnet 4.6"),
            ),
            ("USE2-MP:USE2_CacheWrite1hInputTokenCount-Units", None),
            ("USE2-MP:USE2_cache_write_tokens_1h_standard-Units", None),
            (
                "USE2-MP:USE2_InputTokenCount_Batch-Units",
                Some("Claude Sonnet 4.6 · batch"),
            ),
            (
                "USE2-MP:USE2_OutputTokenCount_Global_Batch-Units",
                Some("Claude Sonnet 4.6 · global · batch"),
            ),
            ("USE2-MP:USE2_Reserved_1Month_InputTPM_Geo-Units", None),
            ("USE2-MP:USE2_input_tokens_flex-Units", None),
            ("no-region-separator", None),
        ] {
            assert_eq!(
                foundation_model_item(sonnet, usage_type).as_deref(),
                item,
                "{usage_type}"
            );
        }
        assert_eq!(
            foundation_model_item(" ", "USE2-MP:USE2_InputTokenCount-Units"),
            None
        );
    }

    #[test]
    fn foundation_model_offers_price_models_by_name() {
        let model =
            |name: &str| serde_json::json!({ "model": name, "feature": "On-demand Inference" });
        let products = [
            ("A", "USE1-MP:USE1_InputTokenCount-Units", "Input tokens"),
            ("B", "USE1-MP:USE1_OutputTokenCount-Units", "Output tokens"),
            (
                "C",
                "USE1-MP:USE1_CacheReadInputTokenCount-Units",
                "Prompt cache read input tokens",
            ),
            (
                "D",
                "USE1-MP:USE1_CacheWriteInputTokenCount-Units",
                "Prompt cache write input tokens",
            ),
            (
                "E",
                "USE1-MP:USE1_CacheWrite1hInputTokenCount-Units",
                "Prompt cache write input tokens",
            ),
            (
                "F",
                "USE1-MP:USE1_InputTokenCount_Global-Units",
                "Input tokens",
            ),
        ];
        let mut document = serde_json::json!({ "products": {}, "terms": { "OnDemand": {} } });
        for (sku, usage_type, inference) in products {
            let (product, term) =
                aws_product(sku, usage_type, inference, model("Claude Sonnet 4.6"));
            document["products"][sku] = product;
            document["terms"]["OnDemand"][sku] = term;
        }
        // A product without a model name prices nothing.
        let (product, term) = aws_product(
            "G",
            "USE1-MP:USE1_InputTokenCount-Units",
            "Input tokens",
            serde_json::json!({}),
        );
        document["products"]["G"] = product;
        document["terms"]["OnDemand"]["G"] = term;
        let mut collector = PriceCollector::default();
        parse_aws_offer(
            document.to_string().as_bytes(),
            AwsOffer::FoundationModels,
            &mut collector,
        )
        .unwrap();
        let mut set = collector.finish(None).unwrap().observations;
        set.sort_by(|a, b| a.item.cmp(&b.item));
        let items: Vec<&str> = set.iter().map(|o| o.item.as_str()).collect();
        assert_eq!(items, ["Claude Sonnet 4.6", "Claude Sonnet 4.6 · global"]);
        let sonnet = &set[0];
        assert_eq!(sonnet.model, None);
        assert_eq!(sonnet.region.as_deref(), Some("us-east-1"));
        for amount in [
            &sonnet.prices.input,
            &sonnet.prices.output,
            &sonnet.prices.cached_input,
            &sonnet.prices.other,
        ] {
            assert_eq!(amount.as_ref().unwrap().as_str(), "0.8");
        }
        assert_eq!(set[1].prices.output, None);

        // The Bedrock offer keeps ignoring cache writes.
        let mut collector = PriceCollector::default();
        parse_aws_offer(
            document.to_string().as_bytes(),
            AwsOffer::Bedrock,
            &mut collector,
        )
        .unwrap();
        assert!(
            collector
                .finish(None)
                .unwrap()
                .observations
                .iter()
                .all(|o| o.prices.other.is_none())
        );
    }

    #[test]
    fn foundation_model_region_index_lists_its_own_offers() {
        let path =
            "/offers/v1.0/aws/AmazonBedrockFoundationModels/20261012084008/us-east-2/index.json";
        let index = serde_json::json!({ "regions": {
            "us-east-2": { "regionCode": "us-east-2", "currentVersionUrl": path },
        }});
        let body = index.to_string();
        assert_eq!(
            parse_aws_region_index(body.as_bytes(), AwsOffer::FoundationModels)
                .unwrap()
                .offer_paths,
            [path]
        );
        assert!(parse_aws_region_index(body.as_bytes(), AwsOffer::Bedrock).is_err());
        assert_eq!(
            AwsOffer::FoundationModels.region_index(),
            "/offers/v1.0/aws/AmazonBedrockFoundationModels/current/region_index.json"
        );
    }

    #[test]
    fn aws_region_index_lists_offer_paths() {
        let index = serde_json::json!({
            "publicationDate": "2025-01-01T00:00:00Z",
            "regions": {
                "us-east-1": { "regionCode": "us-east-1",
                    "currentVersionUrl": "/offers/v1.0/aws/AmazonBedrock/20250101/us-east-1/index.json" },
                "eu-west-1": { "regionCode": "eu-west-1",
                    "currentVersionUrl": "/offers/v1.0/aws/AmazonBedrock/20250101/eu-west-1/index.json" },
            },
        });
        let parsed =
            parse_aws_region_index(index.to_string().as_bytes(), AwsOffer::Bedrock).unwrap();
        assert_eq!(
            parsed.offer_paths,
            [
                "/offers/v1.0/aws/AmazonBedrock/20250101/eu-west-1/index.json",
                "/offers/v1.0/aws/AmazonBedrock/20250101/us-east-1/index.json",
            ]
        );
        for path in [
            "https://elsewhere.example/offers/v1.0/aws/AmazonBedrock/x/index.json",
            "/offers/v1.0/aws/AmazonBedrock/../../x/index.json",
            "/offers/v1.0/aws/AmazonEC2/x/index.json",
            "/offers/v1.0/aws/AmazonBedrock/x/index.json?redirect=1",
        ] {
            let index = serde_json::json!({ "regions": {
                "r": { "regionCode": "r", "currentVersionUrl": path },
            }});
            assert!(
                parse_aws_region_index(index.to_string().as_bytes(), AwsOffer::Bedrock).is_err(),
                "{path}"
            );
        }
    }
}
