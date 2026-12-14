//! Hard-budget accounting primitives.
//!
//! This module contains no database or provider concerns.  Values are checked
//! integers, reservation transitions are explicit, and usage never turns an
//! unknown counter into zero.
use crate::domain::{
    identity::{ApiKeyId, OrganizationId, ServiceAccountId, TeamId, VerifiedIdentity},
    inference::{Usage, UsageCompleteness, UsageQuality},
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::{fmt, num::NonZeroU32};
use uuid::Uuid;

/// Money units per smallest unit of a currency. Every monetary integer —
/// catalog per-token prices, budget limits, reservations, charges — counts
/// units of 10⁻⁶ of the currency's smallest unit: micro-cents for USD and
/// EUR, micro-yen for JPY. $2.50 per million tokens is 250 per token, and a
/// $100 budget is 10¹⁰. Amounts in different currencies are never converted
/// or summed.
pub const MONEY_SCALE: i64 = 1_000_000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct ReservationId(pub Uuid);
impl ReservationId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct TraceId(pub Uuid);
impl TraceId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct QuotaScope {
    pub organization_id: OrganizationId,
    pub team_id: Option<TeamId>,
    pub service_account_id: Option<ServiceAccountId>,
    /// The key the request was made with: its budget and rate-limit policy,
    /// if it has them, apply too. Stored with a reservation for the key's
    /// rate limits (and before migrations 0150 to 0155, not at all); settlement goes
    /// through the buckets the reservation was allocated.
    #[serde(default)]
    pub api_key_id: Option<ApiKeyId>,
}
impl QuotaScope {
    pub fn organization(id: OrganizationId) -> Self {
        Self {
            organization_id: id,
            team_id: None,
            service_account_id: None,
            api_key_id: None,
        }
    }
    pub fn from_identity(identity: &VerifiedIdentity) -> Result<Self, AccountingError> {
        let scope = Self {
            organization_id: identity.organization_id,
            team_id: identity.team_id,
            service_account_id: Some(identity.service_account_id),
            api_key_id: identity.api_key_id,
        };
        scope.validate().map(|_| scope)
    }
    pub fn validate(&self) -> Result<(), AccountingError> {
        if self.team_id.is_none() && self.service_account_id.is_none() {
            return Ok(());
        }
        if self.team_id.is_some() || self.service_account_id.is_some() {
            return Ok(());
        }
        Err(AccountingError::InvalidScope)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ReservationState {
    Reserved,
    Claimed,
    Settled,
    Released,
    Unknown,
    Expired,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum AllocationState {
    Held,
    Settled,
    Released,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct BudgetAmount(i64);
impl BudgetAmount {
    pub fn new(value: i64) -> Result<Self, AccountingError> {
        if value < 0 {
            Err(AccountingError::NegativeAmount)
        } else {
            Ok(Self(value))
        }
    }
    pub fn zero() -> Self {
        Self(0)
    }
    pub fn value(self) -> i64 {
        self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Currency(String);
impl Currency {
    pub fn new(value: impl Into<String>) -> Result<Self, AccountingError> {
        let value = value.into();
        if value.len() != 3 || !value.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(AccountingError::InvalidCurrency);
        }
        Ok(Self(value))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl<'de> Deserialize<'de> for Currency {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum UsageConfidence {
    Exact,
    Estimated,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum PricingConfidence {
    Known,
    Conservative,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageCounters {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cached_input: Option<u64>,
    pub reasoning: Option<u64>,
    pub other: Option<u64>,
    /// Images generated (D-037); absent for other operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<u64>,
    /// Audio input and output tokens (D-038), each part of `input` and
    /// `output`; absent where none were reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_output: Option<u64>,
    /// Seconds of audio transcribed and characters spoken (D-038); absent
    /// for other operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub characters: Option<u64>,
    /// MCP tool calls (D-044); absent for other operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<u64>,
}
impl UsageCounters {
    pub fn from_usage(usage: &Usage) -> Self {
        let value = |v: Option<crate::domain::inference::TokenCounter>| v.and_then(|c| c.value());
        Self {
            input: value(usage.input_tokens()),
            output: value(usage.output_tokens()),
            cached_input: value(usage.cached_input_tokens()),
            reasoning: value(usage.reasoning_tokens()),
            other: value(usage.other_tokens()),
            images: value(usage.image_count()),
            audio_input: value(usage.audio_input_tokens()),
            audio_output: value(usage.audio_output_tokens()),
            audio_seconds: value(usage.audio_seconds()),
            characters: value(usage.characters()),
            calls: value(usage.calls()),
        }
    }
    pub fn confidence(usage: &Usage) -> UsageConfidence {
        match usage.quality() {
            UsageQuality::Exact => UsageConfidence::Exact,
            UsageQuality::Estimated => UsageConfidence::Estimated,
            UsageQuality::Unknown => UsageConfidence::Unknown,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PriceSnapshot {
    pub input_minor_per_token: i64,
    pub output_minor_per_token: i64,
    pub cached_input_minor_per_token: i64,
    pub reasoning_minor_per_token: i64,
    pub other_minor_per_token: i64,
    pub version: String,
    pub confidence: PricingConfidence,
    /// What one generated image costs (D-037): the deployment's per-image
    /// price for the size and quality the request takes, or zero where it is
    /// priced by tokens and for every other operation. Left out of the
    /// serialized form when zero.
    #[serde(default, skip_serializing_if = "is_zero_price")]
    pub image_minor_per_image: i64,
    /// The audio prices (D-038), each zero unless the deployment sets it and
    /// left out of the serialized form when zero: audio input and output
    /// tokens (zero charges them at the input and output prices), a second
    /// of audio transcribed and a character spoken.
    #[serde(default, skip_serializing_if = "is_zero_price")]
    pub audio_input_minor_per_token: i64,
    #[serde(default, skip_serializing_if = "is_zero_price")]
    pub audio_output_minor_per_token: i64,
    #[serde(default, skip_serializing_if = "is_zero_price")]
    pub minor_per_second: i64,
    #[serde(default, skip_serializing_if = "is_zero_price")]
    pub minor_per_character: i64,
    /// What one MCP tool call costs (D-044): the price an administrator set
    /// for the tool, zero for an unpriced tool and every other operation.
    /// Left out of the serialized form when zero.
    #[serde(default, skip_serializing_if = "is_zero_price")]
    pub minor_per_call: i64,
}

/// A price's audio dimensions (D-038), in the order the catalog lists them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AudioPrices {
    pub audio_input_minor_per_token: i64,
    pub audio_output_minor_per_token: i64,
    pub minor_per_second: i64,
    pub minor_per_character: i64,
}

fn is_zero_price(value: &i64) -> bool {
    *value == 0
}

impl PriceSnapshot {
    pub fn new(input: i64, output: i64, cached_input: i64) -> Result<Self, AccountingError> {
        Self::configured(
            input,
            output,
            cached_input,
            "test",
            PricingConfidence::Known,
        )
    }
    pub fn configured(
        input: i64,
        output: i64,
        cached_input: i64,
        version: impl Into<String>,
        confidence: PricingConfidence,
    ) -> Result<Self, AccountingError> {
        Self::configured_with_breakdown(input, output, cached_input, 0, 0, version, confidence)
    }
    pub fn configured_with_breakdown(
        input: i64,
        output: i64,
        cached_input: i64,
        reasoning: i64,
        other: i64,
        version: impl Into<String>,
        confidence: PricingConfidence,
    ) -> Result<Self, AccountingError> {
        if [input, output, cached_input, reasoning, other]
            .iter()
            .any(|v| *v < 0)
        {
            return Err(AccountingError::NegativePrice);
        }
        let version = version.into();
        if version.trim().is_empty() || version.len() > 128 {
            return Err(AccountingError::InvalidPriceVersion);
        }
        Ok(Self {
            input_minor_per_token: input,
            output_minor_per_token: output,
            cached_input_minor_per_token: cached_input,
            reasoning_minor_per_token: reasoning,
            other_minor_per_token: other,
            version,
            confidence,
            image_minor_per_image: 0,
            audio_input_minor_per_token: 0,
            audio_output_minor_per_token: 0,
            minor_per_second: 0,
            minor_per_character: 0,
            minor_per_call: 0,
        })
    }

    /// A price charging `minor_per_call` for each MCP tool call and nothing
    /// else (D-044).
    pub fn per_call(
        minor_per_call: i64,
        version: impl Into<String>,
    ) -> Result<Self, AccountingError> {
        if minor_per_call < 0 {
            return Err(AccountingError::NegativePrice);
        }
        let mut price = Self::configured(0, 0, 0, version, PricingConfidence::Known)?;
        price.minor_per_call = minor_per_call;
        Ok(price)
    }

    /// The same price, charging `minor_per_call` for each tool call
    /// (D-044).
    pub fn with_call_price(mut self, minor_per_call: i64) -> Result<Self, AccountingError> {
        if minor_per_call < 0 {
            return Err(AccountingError::NegativePrice);
        }
        self.minor_per_call = minor_per_call;
        Ok(self)
    }

    /// The same price, charging `minor_per_image` for each generated image
    /// (D-037).
    pub fn with_image_price(mut self, minor_per_image: i64) -> Result<Self, AccountingError> {
        if minor_per_image < 0 {
            return Err(AccountingError::NegativePrice);
        }
        self.image_minor_per_image = minor_per_image;
        Ok(self)
    }

    /// The same price with `prices`' audio dimensions (D-038).
    pub fn with_audio_prices(mut self, prices: AudioPrices) -> Result<Self, AccountingError> {
        if [
            prices.audio_input_minor_per_token,
            prices.audio_output_minor_per_token,
            prices.minor_per_second,
            prices.minor_per_character,
        ]
        .iter()
        .any(|value| *value < 0)
        {
            return Err(AccountingError::NegativePrice);
        }
        self.audio_input_minor_per_token = prices.audio_input_minor_per_token;
        self.audio_output_minor_per_token = prices.audio_output_minor_per_token;
        self.minor_per_second = prices.minor_per_second;
        self.minor_per_character = prices.minor_per_character;
        Ok(self)
    }

    /// The price's audio dimensions (D-038).
    pub fn audio_prices(&self) -> AudioPrices {
        AudioPrices {
            audio_input_minor_per_token: self.audio_input_minor_per_token,
            audio_output_minor_per_token: self.audio_output_minor_per_token,
            minor_per_second: self.minor_per_second,
            minor_per_character: self.minor_per_character,
        }
    }

    /// What an audio input token costs (D-038): its own price, or the input
    /// price where there is none.
    pub fn audio_input_rate(&self) -> i64 {
        if self.audio_input_minor_per_token == 0 {
            self.input_minor_per_token
        } else {
            self.audio_input_minor_per_token
        }
    }

    /// What an audio output token costs (D-038): its own price, or the
    /// output price where there is none.
    pub fn audio_output_rate(&self) -> i64 {
        if self.audio_output_minor_per_token == 0 {
            self.output_minor_per_token
        } else {
            self.audio_output_minor_per_token
        }
    }

    /// Whether the price charges a unit other than tokens (D-037, D-038):
    /// images, seconds or characters. Such a call may report no tokens.
    pub fn priced_by_unit(&self) -> bool {
        self.image_minor_per_image > 0
            || self.minor_per_second > 0
            || self.minor_per_character > 0
            || self.minor_per_call > 0
    }

    /// What `calls` MCP tool calls cost at the per-call price (D-044).
    pub fn reserve_calls(&self, calls: u64) -> Result<BudgetAmount, AccountingError> {
        let total = (calls as i128)
            .checked_mul(self.minor_per_call as i128)
            .ok_or(AccountingError::Overflow)?;
        BudgetAmount::new(i64::try_from(total).map_err(|_| AccountingError::Overflow)?)
    }

    /// What `seconds` of audio and `characters` of text cost at the
    /// per-second and per-character prices (D-038).
    pub fn reserve_units(
        &self,
        seconds: u64,
        characters: u64,
    ) -> Result<BudgetAmount, AccountingError> {
        let total = (seconds as i128)
            .checked_mul(self.minor_per_second as i128)
            .and_then(|value| {
                value.checked_add(
                    (characters as i128).checked_mul(self.minor_per_character as i128)?,
                )
            })
            .ok_or(AccountingError::Overflow)?;
        BudgetAmount::new(i64::try_from(total).map_err(|_| AccountingError::Overflow)?)
    }

    /// What `images` images cost at the per-image price.
    pub fn reserve_images(&self, images: u64) -> Result<BudgetAmount, AccountingError> {
        let total = (images as i128)
            .checked_mul(self.image_minor_per_image as i128)
            .ok_or(AccountingError::Overflow)?;
        BudgetAmount::new(i64::try_from(total).map_err(|_| AccountingError::Overflow)?)
    }
    /// The highest of `prices` in every dimension, to reserve a request
    /// that may be served at any of them (a route over several deployments,
    /// D-023), or `None` when there are none. Reasoning is held at the
    /// highest rate a reasoning token may cost, which for a price without a
    /// reasoning price is its output price. Only reserved, never charged.
    pub fn ceiling<'a>(prices: impl IntoIterator<Item = &'a PriceSnapshot>) -> Option<Self> {
        prices
            .into_iter()
            .fold(None, |ceiling: Option<Self>, price| {
                Some(match ceiling {
                    None => Self {
                        reasoning_minor_per_token: price.reasoning_rate(),
                        audio_input_minor_per_token: price.audio_input_rate(),
                        audio_output_minor_per_token: price.audio_output_rate(),
                        version: "route-ceiling".into(),
                        ..price.clone()
                    },
                    Some(ceiling) => Self {
                        input_minor_per_token: ceiling
                            .input_minor_per_token
                            .max(price.input_minor_per_token),
                        output_minor_per_token: ceiling
                            .output_minor_per_token
                            .max(price.output_minor_per_token),
                        cached_input_minor_per_token: ceiling
                            .cached_input_minor_per_token
                            .max(price.cached_input_minor_per_token),
                        reasoning_minor_per_token: ceiling
                            .reasoning_minor_per_token
                            .max(price.reasoning_rate()),
                        other_minor_per_token: ceiling
                            .other_minor_per_token
                            .max(price.other_minor_per_token),
                        image_minor_per_image: ceiling
                            .image_minor_per_image
                            .max(price.image_minor_per_image),
                        // Audio tokens are held at the dearest rate they may
                        // be charged at, their own or the plain one.
                        audio_input_minor_per_token: ceiling
                            .audio_input_rate()
                            .max(price.audio_input_rate()),
                        audio_output_minor_per_token: ceiling
                            .audio_output_rate()
                            .max(price.audio_output_rate()),
                        minor_per_second: ceiling.minor_per_second.max(price.minor_per_second),
                        minor_per_character: ceiling
                            .minor_per_character
                            .max(price.minor_per_character),
                        minor_per_call: ceiling.minor_per_call.max(price.minor_per_call),
                        version: ceiling.version,
                        confidence: ceiling.confidence,
                    },
                })
            })
    }
    pub fn charge_tokens(
        &self,
        input: u64,
        output: u64,
        cached: u64,
    ) -> Result<BudgetAmount, AccountingError> {
        self.charge_tokens_with_breakdown(input, output, cached, 0, 0)
    }
    pub fn charge_tokens_with_breakdown(
        &self,
        input: u64,
        output: u64,
        cached: u64,
        reasoning: u64,
        other: u64,
    ) -> Result<BudgetAmount, AccountingError> {
        let uncached = input
            .checked_sub(cached)
            .ok_or(AccountingError::InvalidUsage)? as i128;
        let total = uncached
            .checked_mul(self.input_minor_per_token as i128)
            .and_then(|v| {
                v.checked_add((output as i128).checked_mul(self.output_minor_per_token as i128)?)
            })
            .and_then(|v| {
                v.checked_add(
                    (cached as i128).checked_mul(self.cached_input_minor_per_token as i128)?,
                )
            })
            .and_then(|v| {
                v.checked_add((reasoning as i128).checked_mul(self.reasoning_rate() as i128)?)
            })
            .and_then(|v| {
                v.checked_add((other as i128).checked_mul(self.other_minor_per_token as i128)?)
            })
            .ok_or(AccountingError::Overflow)?;
        if total > i64::MAX as i128 {
            return Err(AccountingError::Overflow);
        }
        BudgetAmount::new(total as i64)
    }
    /// What a reasoning token costs. Usage counts reasoning apart from
    /// output, and providers bill it as output, so a price that publishes
    /// no reasoning price (zero) charges it at the output price.
    pub fn reasoning_rate(&self) -> i64 {
        if self.reasoning_minor_per_token == 0 {
            self.output_minor_per_token
        } else {
            self.reasoning_minor_per_token
        }
    }
    pub fn reserve_tokens(
        &self,
        input_bound: u64,
        output_cap: u64,
    ) -> Result<BudgetAmount, AccountingError> {
        // Any prompt token may be read from or written to a prompt cache
        // (Anthropic and Bedrock report cache writes as `other`, charged
        // on top of the uncached input), so the input bound is reserved at
        // the dearest of the three: a prompt written to the cache whole
        // stays within what was reserved.
        // Any of them may be audio (D-038), charged at its own rate.
        let input_rate = self
            .input_minor_per_token
            .max(self.cached_input_minor_per_token)
            .max(self.other_minor_per_token)
            .max(self.audio_input_rate());
        let input = (input_bound as i128)
            .checked_mul(input_rate as i128)
            .ok_or(AccountingError::Overflow)?;
        let output_rate = (self.output_minor_per_token.max(self.audio_output_rate()) as i128)
            .checked_add(self.reasoning_rate() as i128)
            .and_then(|v| v.checked_add(self.other_minor_per_token as i128))
            .ok_or(AccountingError::Overflow)?;
        let total = input
            .checked_add(
                (output_cap as i128)
                    .checked_mul(output_rate)
                    .ok_or(AccountingError::Overflow)?,
            )
            .ok_or(AccountingError::Overflow)?;
        if total > i64::MAX as i128 {
            return Err(AccountingError::Overflow);
        }
        BudgetAmount::new(total as i64)
    }
    pub fn charge(&self, usage: &Usage) -> Result<UsageCalculation, AccountingError> {
        if usage.completeness() != UsageCompleteness::Complete
            || usage.quality() != UsageQuality::Exact
        {
            return Err(AccountingError::UnknownUsage);
        }
        let c = UsageCounters::from_usage(usage);
        // Priced per image (D-037), second or character (D-038), a call
        // charges its units and whatever tokens it reports: Imagen,
        // Bedrock's image models, DALL·E, Whisper and `tts-1` report none.
        // Otherwise input and output must be known, as ever.
        let per_unit = self.priced_by_unit();
        let token = |value: Option<u64>| {
            if per_unit {
                Ok(value.unwrap_or(0))
            } else {
                value.ok_or(AccountingError::UnknownUsage)
            }
        };
        let input = token(c.input)?;
        let output = token(c.output)?;
        let cached = optional_billable_counter(c.cached_input, self.cached_input_minor_per_token)?;
        // Audio tokens are part of input and output (D-038), charged at
        // their own rate: of the uncached input, as many as were audio; of
        // the output, as many as were audio.
        let uncached = input
            .checked_sub(cached)
            .ok_or(AccountingError::InvalidUsage)?;
        let audio_input = c.audio_input.unwrap_or(0).min(uncached);
        let audio_output = c.audio_output.unwrap_or(0).min(output);
        let tokens = self.charge_tokens_with_breakdown(
            input - audio_input,
            output - audio_output,
            cached,
            optional_billable_counter(c.reasoning, self.reasoning_minor_per_token)?,
            optional_billable_counter(c.other, self.other_minor_per_token)?,
        )?;
        let audio = (audio_input as i128)
            .checked_mul(self.audio_input_rate() as i128)
            .and_then(|value| {
                value.checked_add(
                    (audio_output as i128).checked_mul(self.audio_output_rate() as i128)?,
                )
            })
            .and_then(|value| i64::try_from(value).ok())
            .ok_or(AccountingError::Overflow)?;
        let images = self.reserve_images(optional_billable_counter(
            c.images,
            self.image_minor_per_image,
        )?)?;
        let units = self.reserve_units(
            optional_billable_counter(c.audio_seconds, self.minor_per_second)?,
            optional_billable_counter(c.characters, self.minor_per_character)?,
        )?;
        let calls = self.reserve_calls(optional_billable_counter(c.calls, self.minor_per_call)?)?;
        let amount = [audio, images.value(), units.value(), calls.value()]
            .into_iter()
            .try_fold(tokens.value(), i64::checked_add)
            .ok_or(AccountingError::Overflow)
            .and_then(BudgetAmount::new)?;
        Ok(UsageCalculation {
            amount,
            counters: c,
            confidence: UsageCounters::confidence(usage),
        })
    }
}

fn optional_billable_counter(value: Option<u64>, price: i64) -> Result<u64, AccountingError> {
    match value {
        Some(value) => Ok(value),
        None if price == 0 => Ok(0),
        None => Err(AccountingError::UnknownUsage),
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageCalculation {
    pub amount: BudgetAmount,
    pub counters: UsageCounters,
    pub confidence: UsageConfidence,
}
pub fn calculate_usage(
    price: PriceSnapshot,
    usage: &Usage,
) -> Result<UsageCalculation, AccountingError> {
    price.charge(usage)
}

/// Safe, fixed-shape trace details. It cannot carry prompts, completions, or
/// arbitrary provider JSON.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TraceMetadata {
    pub input_bound: u64,
    pub output_cap: Option<u32>,
    pub currency: String,
}
impl TraceMetadata {
    pub fn new(input_bound: u64, output_cap: impl Into<Option<u32>>, currency: Currency) -> Self {
        Self {
            input_bound,
            output_cap: output_cap.into(),
            currency: currency.0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Reservation {
    pub id: ReservationId,
    pub scope: QuotaScope,
    pub idempotency_key: String,
    pub fingerprint: Vec<u8>,
    pub reserved: BudgetAmount,
    pub expires_at: DateTime<Utc>,
    pub state: ReservationState,
    pub price: PriceSnapshot,
    pub currency: Currency,
    pub output_token_cap: Option<NonZeroU32>,
    pub deployment: String,
    pub model: String,
    pub trace_id: TraceId,
    pub catalog_provenance: Option<CatalogProvenance>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CatalogProvenance {
    pub release_id: uuid::Uuid,
    pub route_id: uuid::Uuid,
    pub deployment_id: uuid::Uuid,
    pub price_id: uuid::Uuid,
    pub digest: [u8; 32],
    pub operation: String,
    pub family: String,
    pub price_source: String,
    pub chat_input_count_mode: String,
    /// The organization price override that replaced the catalog price, if any.
    #[serde(default)]
    pub price_override_id: Option<uuid::Uuid>,
}
impl Reservation {
    pub fn can_claim(&self, now: DateTime<Utc>) -> Result<(), AccountingError> {
        if self.state != ReservationState::Reserved {
            return Err(AccountingError::InvalidTransition);
        }
        if self.expires_at <= now {
            return Err(AccountingError::Expired);
        }
        Ok(())
    }
    pub fn claim_at(&mut self, now: DateTime<Utc>) -> Result<(), AccountingError> {
        if self.state == ReservationState::Claimed {
            return Ok(());
        }
        self.can_claim(now)?;
        self.state = ReservationState::Claimed;
        Ok(())
    }
    pub fn mark_unknown(&mut self) -> Result<(), AccountingError> {
        if self.state != ReservationState::Claimed {
            return Err(AccountingError::InvalidTransition);
        }
        self.state = ReservationState::Unknown;
        Ok(())
    }
    pub fn settle(&mut self, amount: BudgetAmount) -> Result<(), AccountingError> {
        if self.state == ReservationState::Settled {
            if amount.value() <= self.reserved.value() {
                return Ok(());
            }
            return Err(AccountingError::InvalidTransition);
        }
        if !matches!(
            self.state,
            ReservationState::Claimed | ReservationState::Unknown
        ) || amount.value() > self.reserved.value()
        {
            return Err(AccountingError::InvalidTransition);
        }
        self.state = ReservationState::Settled;
        Ok(())
    }
    pub fn expire_at(&mut self, now: DateTime<Utc>) -> Result<(), AccountingError> {
        if self.state != ReservationState::Reserved || self.expires_at > now {
            return Err(AccountingError::InvalidTransition);
        }
        self.state = ReservationState::Expired;
        Ok(())
    }
    pub fn ttl_from(now: DateTime<Utc>, seconds: i64) -> Result<DateTime<Utc>, AccountingError> {
        if seconds <= 0 {
            return Err(AccountingError::InvalidTtl);
        }
        now.checked_add_signed(Duration::seconds(seconds))
            .ok_or(AccountingError::Overflow)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountingError {
    InvalidScope,
    NegativeAmount,
    NegativePrice,
    InvalidPriceVersion,
    Overflow,
    UnknownUsage,
    InvalidTransition,
    Expired,
    InvalidTtl,
    InvalidFingerprint,
    InvalidIdempotency,
    InvalidUsage,
    InvalidCurrency,
}
impl fmt::Display for AccountingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidScope => "invalid quota scope",
            Self::NegativeAmount => "amount cannot be negative",
            Self::NegativePrice => "price cannot be negative",
            Self::InvalidPriceVersion => "price version is invalid",
            Self::Overflow => "accounting integer overflow",
            Self::UnknownUsage => "provider usage is unknown",
            Self::InvalidTransition => "invalid reservation transition",
            Self::Expired => "reservation expired",
            Self::InvalidTtl => "invalid reservation ttl",
            Self::InvalidFingerprint => "invalid fingerprint",
            Self::InvalidIdempotency => "invalid idempotency key",
            Self::InvalidUsage => "invalid provider usage",
            Self::InvalidCurrency => "invalid currency",
        })
    }
}
impl std::error::Error for AccountingError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::inference::{TokenCounter, Usage};
    #[test]
    fn a_prompt_written_to_the_cache_whole_stays_within_its_reservation() {
        // Input 100, output 500, cache reads 10, cache writes 125 per token.
        let price = PriceSnapshot::configured_with_breakdown(
            100,
            500,
            10,
            0,
            125,
            "cache",
            PricingConfidence::Known,
        )
        .unwrap();
        let reserved = price.reserve_tokens(10_000, 1).unwrap().value();
        // Every prompt token written to the cache, one output token.
        let usage = Usage::complete(
            TokenCounter::exact(0),
            TokenCounter::exact(1),
            Some(TokenCounter::exact(0)),
            None,
            Some(TokenCounter::exact(10_000)),
        )
        .unwrap();
        let charged = price.charge(&usage).unwrap().amount.value();
        assert_eq!(charged, 10_000 * 125 + 500);
        assert!(charged <= reserved, "{charged} > {reserved}");
    }

    #[test]
    fn a_route_reserves_at_the_highest_price_of_each_dimension() {
        let a =
            PriceSnapshot::configured_with_breakdown(5, 10, 1, 0, 0, "a", PricingConfidence::Known)
                .unwrap();
        let b =
            PriceSnapshot::configured_with_breakdown(3, 12, 2, 7, 1, "b", PricingConfidence::Known)
                .unwrap();
        let ceiling = PriceSnapshot::ceiling([&a, &b]).unwrap();
        assert_eq!(
            (
                ceiling.input_minor_per_token,
                ceiling.output_minor_per_token,
                ceiling.cached_input_minor_per_token,
                ceiling.other_minor_per_token,
            ),
            (5, 12, 2, 1)
        );
        // `a` charges reasoning at its output price, 10, above `b`'s 7.
        assert_eq!(ceiling.reasoning_rate(), 10);
        assert!(PriceSnapshot::ceiling([]).is_none());
    }
    #[test]
    fn checked_pricing_excludes_cached_tokens_from_uncached_input() {
        let p = PriceSnapshot::new(2, 5, 1).unwrap();
        let u = Usage::complete(
            TokenCounter::exact(10),
            TokenCounter::exact(4),
            Some(TokenCounter::exact(2)),
            None,
            None,
        )
        .unwrap();
        assert_eq!(p.charge(&u).unwrap().amount.value(), 38);
    }
    #[test]
    fn unknown_usage_is_not_zero() {
        assert_eq!(
            PriceSnapshot::new(1, 1, 1)
                .unwrap()
                .charge(&Usage::unavailable()),
            Err(AccountingError::UnknownUsage)
        );
    }

    #[test]
    fn positive_optional_prices_require_concrete_counters() {
        let missing_cached = Usage::complete(
            TokenCounter::exact(2),
            TokenCounter::exact(1),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            PriceSnapshot::configured_with_breakdown(
                1,
                1,
                1,
                0,
                0,
                "v1",
                PricingConfidence::Known,
            )
            .unwrap()
            .charge(&missing_cached),
            Err(AccountingError::UnknownUsage)
        );

        let missing_reasoning = Usage::complete(
            TokenCounter::exact(2),
            TokenCounter::exact(1),
            None,
            None,
            Some(TokenCounter::exact(0)),
        )
        .unwrap();
        assert_eq!(
            PriceSnapshot::configured_with_breakdown(
                1,
                1,
                0,
                1,
                0,
                "v1",
                PricingConfidence::Known,
            )
            .unwrap()
            .charge(&missing_reasoning),
            Err(AccountingError::UnknownUsage)
        );

        let missing_other = Usage::complete(
            TokenCounter::exact(2),
            TokenCounter::exact(1),
            None,
            Some(TokenCounter::exact(0)),
            None,
        )
        .unwrap();
        assert_eq!(
            PriceSnapshot::configured_with_breakdown(
                1,
                1,
                0,
                0,
                1,
                "v1",
                PricingConfidence::Known,
            )
            .unwrap()
            .charge(&missing_other),
            Err(AccountingError::UnknownUsage)
        );
    }

    #[test]
    fn zero_priced_optional_counters_default_to_zero() {
        let usage = Usage::complete(
            TokenCounter::exact(4),
            TokenCounter::exact(5),
            None,
            None,
            None,
        )
        .unwrap();
        let price =
            PriceSnapshot::configured_with_breakdown(2, 3, 0, 0, 0, "v1", PricingConfidence::Known)
                .unwrap();
        assert_eq!(price.charge(&usage).unwrap().amount.value(), 23);
    }

    #[test]
    fn embedding_usage_settles_under_a_cached_input_price() {
        let price = PriceSnapshot::new(2, 0, 2).unwrap();
        let usage = Usage::embedding(TokenCounter::exact(20)).unwrap();
        assert_eq!(price.charge(&usage).unwrap().amount.value(), 40);
        // Usage that leaves the cached dimension out is unknown to that price.
        let bare = Usage::complete(
            TokenCounter::exact(20),
            TokenCounter::exact(0),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(price.charge(&bare), Err(AccountingError::UnknownUsage));
    }

    #[test]
    fn estimated_complete_usage_cannot_be_hard_settled() {
        let usage = Usage::complete(
            TokenCounter::estimated(2),
            TokenCounter::estimated(1),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            PriceSnapshot::configured(1, 1, 1, "v1", PricingConfidence::Conservative)
                .unwrap()
                .charge(&usage),
            Err(AccountingError::UnknownUsage)
        );
    }

    #[test]
    fn hard_budget_reserve_covers_all_possible_billed_counters() {
        let price = PriceSnapshot::configured_with_breakdown(
            2,
            3,
            7,
            5,
            11,
            "v1",
            PricingConfidence::Conservative,
        )
        .unwrap();
        // The input bound at the dearest prompt rate (cache writes, 11), the
        // output cap at output, reasoning and other together.
        assert_eq!(
            price.reserve_tokens(10, 4).unwrap().value(),
            10 * 11 + 4 * (3 + 5 + 11)
        );
        let usage = Usage::complete(
            TokenCounter::exact(10),
            TokenCounter::exact(4),
            Some(TokenCounter::exact(2)),
            Some(TokenCounter::exact(1)),
            Some(TokenCounter::exact(1)),
        )
        .unwrap();
        assert_eq!(price.charge(&usage).unwrap().amount.value(), 58);
    }

    #[test]
    fn unpriced_reasoning_is_charged_and_reserved_as_output() {
        // Usage counts reasoning apart from output; a price with no
        // reasoning price charges it at the output price, as providers do.
        let price =
            PriceSnapshot::configured_with_breakdown(2, 3, 1, 0, 0, "v1", PricingConfidence::Known)
                .unwrap();
        assert_eq!(price.reasoning_rate(), 3);
        let usage = Usage::complete(
            TokenCounter::exact(10),
            TokenCounter::exact(4),
            Some(TokenCounter::exact(0)),
            Some(TokenCounter::exact(6)),
            None,
        )
        .unwrap();
        assert_eq!(price.charge(&usage).unwrap().amount.value(), 20 + 12 + 18);
        assert_eq!(price.reserve_tokens(10, 4).unwrap().value(), 20 + 4 * 6);
        // A published reasoning price applies as is.
        let priced =
            PriceSnapshot::configured_with_breakdown(2, 3, 1, 5, 0, "v1", PricingConfidence::Known)
                .unwrap();
        assert_eq!(priced.reasoning_rate(), 5);
        assert_eq!(priced.charge(&usage).unwrap().amount.value(), 20 + 12 + 30);
    }
    #[test]
    fn identity_scope_is_derived() {
        let i = VerifiedIdentity {
            admission_constraints: None,
            model_access: Default::default(),
            organization_id: OrganizationId::new(),
            service_account_id: ServiceAccountId::new(),
            team_id: None,
            api_key_id: None,
            scopes: vec![],
            end_user: None,
            idempotency: Default::default(),
        };
        assert_eq!(
            QuotaScope::from_identity(&i).unwrap().service_account_id,
            Some(i.service_account_id)
        );
    }

    #[test]
    fn images_are_charged_per_image_with_whatever_tokens_are_reported() {
        let price =
            PriceSnapshot::configured_with_breakdown(2, 0, 0, 0, 0, "v1", PricingConfidence::Known)
                .unwrap()
                .with_image_price(4_000)
                .unwrap();
        // No tokens reported: the images alone.
        let usage = Usage::images(2, None, None);
        assert_eq!(price.charge(&usage).unwrap().amount.value(), 8_000);
        assert_eq!(price.charge(&usage).unwrap().counters.images, Some(2));
        // Reported prompt tokens are charged too.
        let usage = Usage::images(1, Some(TokenCounter::exact(10)), None);
        assert_eq!(price.charge(&usage).unwrap().amount.value(), 4_020);
        assert_eq!(price.reserve_images(3).unwrap().value(), 12_000);
        // Priced by tokens, an image call needs its tokens.
        let tokens =
            PriceSnapshot::configured_with_breakdown(2, 5, 0, 0, 0, "v1", PricingConfidence::Known)
                .unwrap();
        assert_eq!(
            tokens.charge(&Usage::images(1, None, None)),
            Err(AccountingError::UnknownUsage)
        );
        let usage = Usage::images(
            1,
            Some(TokenCounter::exact(10)),
            Some(TokenCounter::exact(100)),
        );
        assert_eq!(tokens.charge(&usage).unwrap().amount.value(), 20 + 500);
        // A route holds its dearest image.
        let ceiling = PriceSnapshot::ceiling([&price, &tokens]).unwrap();
        assert_eq!(ceiling.image_minor_per_image, 4_000);
        assert_eq!(ceiling.output_minor_per_token, 5);
        assert!(price.clone().with_image_price(-1).is_err());
    }

    #[test]
    fn usage_without_images_keeps_its_serialized_form() {
        let usage = Usage::complete(
            TokenCounter::exact(1),
            TokenCounter::exact(2),
            None,
            None,
            None,
        )
        .unwrap();
        let value = serde_json::to_value(usage).unwrap();
        assert!(value.get("images").is_none(), "{value}");
        let price = PriceSnapshot::new(1, 1, 1).unwrap();
        assert!(
            serde_json::to_value(&price)
                .unwrap()
                .get("image_minor_per_image")
                .is_none()
        );
        // Image usage round-trips, complete without token counters.
        let images = Usage::images(3, None, None);
        let back: Usage = serde_json::from_value(serde_json::to_value(images).unwrap()).unwrap();
        assert_eq!(back, images);
        assert_eq!(back.image_count(), Some(TokenCounter::exact(3)));
    }
}

#[cfg(test)]
mod audio_tests {
    use super::*;
    use crate::domain::inference::{AudioCounters, TokenCounter, Usage};

    fn exact(value: u64) -> Option<TokenCounter> {
        Some(TokenCounter::exact(value))
    }

    #[test]
    fn tool_calls_are_charged_per_call_and_nothing_else() {
        let price = PriceSnapshot::per_call(25, "mcp-policy:1").unwrap();
        assert!(price.priced_by_unit());
        let usage = Usage::tool_calls(1);
        let charged = price.charge(&usage).unwrap();
        assert_eq!(charged.amount.value(), 25);
        assert_eq!(charged.counters.calls, Some(1));
        assert_eq!(charged.counters.input, Some(0));
        assert_eq!(price.reserve_calls(3).unwrap().value(), 75);
        // Unpriced: free, and still settles.
        let free = PriceSnapshot::per_call(0, "unpriced").unwrap();
        assert_eq!(free.charge(&usage).unwrap().amount.value(), 0);
        assert!(PriceSnapshot::per_call(-1, "x").is_err());
        // A price without calls leaves them out of its serialized form, so
        // other prices keep theirs; the ceiling keeps the dearest.
        let tokens = PriceSnapshot::new(1, 2, 0).unwrap();
        assert!(
            !serde_json::to_string(&tokens)
                .unwrap()
                .contains("minor_per_call")
        );
        let ceiling = PriceSnapshot::ceiling([&tokens, &price]).unwrap();
        assert_eq!(ceiling.minor_per_call, 25);
        // Usage without calls serializes as before; with them it round-trips.
        assert!(
            !serde_json::to_string(
                &Usage::complete(
                    TokenCounter::exact(1),
                    TokenCounter::exact(1),
                    None,
                    None,
                    None
                )
                .unwrap()
            )
            .unwrap()
            .contains("calls")
        );
        let round: Usage = serde_json::from_str(&serde_json::to_string(&usage).unwrap()).unwrap();
        assert_eq!(round, usage);
    }

    fn priced(audio: AudioPrices) -> PriceSnapshot {
        PriceSnapshot::new(3, 10, 0)
            .unwrap()
            .with_audio_prices(audio)
            .unwrap()
    }

    #[test]
    fn audio_tokens_are_charged_at_their_rate_or_the_plain_one() {
        let usage = Usage::audio(
            exact(120),
            exact(50),
            AudioCounters {
                input_tokens: exact(100),
                output_tokens: exact(40),
                ..AudioCounters::default()
            },
        );
        let price = priced(AudioPrices {
            audio_input_minor_per_token: 6,
            audio_output_minor_per_token: 50,
            ..AudioPrices::default()
        });
        // 20 text in at 3, 100 audio in at 6; 10 text out at 10, 40 audio
        // out at 50.
        assert_eq!(
            price.charge(&usage).unwrap().amount,
            BudgetAmount::new(60 + 600 + 100 + 2000).unwrap()
        );
        assert_eq!(
            price.charge(&usage).unwrap().counters.audio_input,
            Some(100)
        );
        // Without audio prices, audio is charged as text.
        let plain = priced(AudioPrices::default());
        assert_eq!(
            plain.charge(&usage).unwrap().amount,
            BudgetAmount::new(120 * 3 + 50 * 10).unwrap()
        );
    }

    #[test]
    fn seconds_and_characters_are_charged_by_the_unit() {
        let price = PriceSnapshot::new(0, 0, 0)
            .unwrap()
            .with_audio_prices(AudioPrices {
                minor_per_second: 100,
                ..AudioPrices::default()
            })
            .unwrap();
        assert!(price.priced_by_unit());
        let usage = Usage::audio(
            None,
            None,
            AudioCounters {
                seconds: exact(3),
                ..AudioCounters::default()
            },
        );
        assert_eq!(
            price.charge(&usage).unwrap().amount,
            BudgetAmount::new(300).unwrap()
        );
        assert_eq!(
            price.reserve_units(3, 13).unwrap(),
            BudgetAmount::new(300).unwrap()
        );
        // A usage counting no units and no tokens cannot settle a price by
        // tokens.
        let tokens = priced(AudioPrices::default());
        assert!(!tokens.priced_by_unit());
        let incomplete = Usage::audio(
            None,
            None,
            AudioCounters {
                characters: exact(13),
                ..AudioCounters::default()
            },
        )
        .without_tokens_partial();
        assert!(tokens.charge(&incomplete).is_err());
    }

    /// Seen live (2026-12-02): a transcription or speech priced with a
    /// cached-input rate (as automatic offers copy the input price) settled
    /// unknown, because its usage left the cached count unknown.
    #[test]
    fn audio_usage_settles_where_a_cached_price_is_set() {
        let price = PriceSnapshot::new(3, 10, 3)
            .unwrap()
            .with_audio_prices(AudioPrices {
                audio_input_minor_per_token: 6,
                ..AudioPrices::default()
            })
            .unwrap();
        let transcription = Usage::audio(
            exact(47),
            exact(16),
            AudioCounters {
                input_tokens: exact(47),
                ..AudioCounters::default()
            },
        );
        assert_eq!(
            price.charge(&transcription).unwrap().amount,
            BudgetAmount::new(47 * 6 + 16 * 10).unwrap()
        );
        // Usage counting units alone keeps its token counters unknown.
        let seconds = Usage::audio(
            None,
            None,
            AudioCounters {
                seconds: exact(5),
                ..AudioCounters::default()
            },
        );
        assert_eq!(seconds.cached_input_tokens(), None);
    }

    #[test]
    fn holds_take_the_dearest_audio_rate() {
        let price = priced(AudioPrices {
            audio_input_minor_per_token: 6,
            audio_output_minor_per_token: 50,
            ..AudioPrices::default()
        });
        // Input at 6 (dearer than 3), output at 50 plus reasoning at the
        // output rate.
        assert_eq!(
            price.reserve_tokens(10, 4).unwrap(),
            BudgetAmount::new(10 * 6 + 4 * (50 + 10)).unwrap()
        );
        let ceiling = PriceSnapshot::ceiling([&priced(AudioPrices::default()), &price]).unwrap();
        assert_eq!(ceiling.audio_input_rate(), 6);
        assert_eq!(ceiling.audio_output_rate(), 50);
        assert!(
            price
                .with_audio_prices(AudioPrices {
                    minor_per_second: -1,
                    ..AudioPrices::default()
                })
                .is_err()
        );
    }
}
