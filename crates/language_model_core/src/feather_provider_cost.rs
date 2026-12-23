//! Feather: what a provider says a request cost. Feather has no price table and calculates nothing:
//! an amount is read from the answer of the provider or there is none. Amounts are integers in
//! 10⁻¹² of a US dollar, so that adding many of them loses nothing.

use serde_json::Value;

use crate::chat_completion::ResponseStreamEvent;

/// xAI counts 10¹⁰ ticks to the dollar. https://docs.x.ai/developers/cost-tracking
const PICOS_PER_TICK: i64 = 100;
const PICO_DIGITS: i64 = 12;

/// OpenRouter: `usage.cost`, in US dollars, in the last chunk of a stream.
/// https://openrouter.ai/docs/cookbook/administration/usage-accounting
pub fn open_router_cost(event: &ResponseStreamEvent) -> Option<i64> {
    usd_picos(event.usage.as_ref()?.cost.as_ref()?)
}

/// xAI: `usage.cost_in_usd_ticks`. The name carries its unit, so it is safe to read from any
/// service that speaks xAI's dialect.
pub fn x_ai_cost(event: &ResponseStreamEvent) -> Option<i64> {
    usd_picos_from_ticks(event.usage.as_ref()?.cost_in_usd_ticks.as_ref()?)
}

/// Vercel's AI Gateway: `provider_metadata.gateway.cost`, a decimal text in US dollars.
/// https://vercel.com/docs/ai-gateway/models-and-providers/provider-filtering-and-ordering
pub fn vercel_ai_gateway_cost(event: &ResponseStreamEvent) -> Option<i64> {
    let metadata = event
        .choices
        .first()?
        .delta
        .as_ref()?
        .provider_metadata
        .as_ref()?;
    usd_picos(metadata.get("gateway")?.get("cost")?)
}

pub fn usd_picos_from_ticks(ticks: &Value) -> Option<i64> {
    i64::try_from(ticks.as_u64()?)
        .ok()?
        .checked_mul(PICOS_PER_TICK)
}

/// A number, or a text with a number. `None` for anything else: a field of this name can mean
/// something else at another provider.
fn usd_picos(amount: &Value) -> Option<i64> {
    match amount {
        Value::Number(number) => picos_from_decimal(&number.to_string()),
        Value::String(text) => picos_from_decimal(text),
        _ => None,
    }
}

/// Reads the digits of the text, because a floating point number cannot hold most amounts. The
/// digit after the twelfth one behind the point rounds. `None` for a negative amount, for one that
/// does not fit, and for what is no number.
fn picos_from_decimal(text: &str) -> Option<i64> {
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (text, 0),
    };
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut digits = integer.bytes().chain(fraction.bytes());
    if (integer.is_empty() && fraction.is_empty())
        || !digits.clone().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }

    // How many of the digits stand for whole picos.
    let whole = integer.len() as i64 + i64::from(exponent) + PICO_DIGITS;
    let mut picos = 0i64;
    let mut read = 0i64;
    while read < whole {
        let Some(byte) = digits.next() else {
            break;
        };
        picos = picos.checked_mul(10)?.checked_add(i64::from(byte - b'0'))?;
        read += 1;
    }
    let rounds_up = read == whole && digits.next().is_some_and(|byte| byte >= b'5');
    if picos != 0 {
        // Zeros that the text does not spell out. The loop ends with the first overflow.
        for _ in read..whole {
            picos = picos.checked_mul(10)?;
        }
    }
    picos.checked_add(i64::from(rounds_up))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        LanguageModelCompletionEvent, StopReason,
        chat_completion::{ChatCompletionEventMapper, ResponseStreamResult},
    };
    use serde_json::json;

    fn map(
        reader: fn(&ResponseStreamEvent) -> Option<i64>,
        chunks: &[Value],
    ) -> Vec<LanguageModelCompletionEvent> {
        let mut mapper = ChatCompletionEventMapper::new().with_cost_reader(reader);
        chunks
            .iter()
            .flat_map(|chunk| {
                // As the providers read a line of the stream.
                let chunk = serde_json::from_str::<ResponseStreamResult>(&chunk.to_string())
                    .expect("a chunk of the stream");
                let ResponseStreamResult::Ok(chunk) = chunk else {
                    panic!("an error of the provider");
                };
                mapper.map_event(chunk)
            })
            .map(|event| event.expect("an event"))
            .collect()
    }

    fn costs(events: &[LanguageModelCompletionEvent]) -> Vec<i64> {
        events
            .iter()
            .filter_map(|event| match event {
                LanguageModelCompletionEvent::Cost { usd_picos } => Some(*usd_picos),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn test_an_amount_is_read_digit_by_digit() {
        for (text, expected) in [
            ("0", Some(0)),
            ("18", Some(18_000_000_000_000)),
            ("0.000492", Some(492_000_000)),
            ("4.92e-4", Some(492_000_000)),
            ("4.92E+1", Some(49_200_000_000_000)),
            // No floating point number holds these exactly.
            ("0.1", Some(100_000_000_000)),
            ("1234567.000000000001", Some(1_234_567_000_000_000_001)),
            ("0.0000000000005", Some(1)),
            ("0.00000000000049", Some(0)),
            ("5e-13", Some(1)),
            ("1e-40", Some(0)),
            ("0e999999999", Some(0)),
            ("1e999999999", None),
            ("9999999999", None),
            ("-1", None),
            ("", None),
            (".", None),
            ("1.2.3", None),
            ("$1", None),
            ("NaN", None),
        ] {
            assert_eq!(picos_from_decimal(text), expected, "{text}");
        }
    }

    #[test]
    fn test_open_router_reports_in_the_chunk_after_the_answer() {
        let events = map(
            open_router_cost,
            &[
                json!({"choices": [{"index": 0, "delta": {"content": "Hi"}, "finish_reason": "stop"}]}),
                json!({"choices": [], "usage": {
                    "prompt_tokens": 194, "completion_tokens": 2, "cost": 0.000492,
                    "cost_details": {"upstream_inference_cost": 19},
                }}),
            ],
        );
        assert!(matches!(
            events.as_slice(),
            [
                LanguageModelCompletionEvent::Text(_),
                LanguageModelCompletionEvent::Stop(StopReason::EndTurn),
                LanguageModelCompletionEvent::UsageUpdate(_),
                LanguageModelCompletionEvent::Cost {
                    usd_picos: 492_000_000
                },
            ]
        ));
    }

    #[test]
    fn test_x_ai_reports_ticks() {
        let usage = json!({"choices": [], "usage": {"cost_in_usd_ticks": 37_756_000}});
        let chunks = [usage];
        assert_eq!(costs(&map(x_ai_cost, &chunks)), [3_775_600_000]);
        // Each reader reads only the field of its provider.
        assert_eq!(costs(&map(open_router_cost, &chunks)), [0i64; 0]);
    }

    #[test]
    fn test_vercel_reports_beside_the_last_delta() {
        let events = map(
            vercel_ai_gateway_cost,
            &[json!({
                "choices": [{
                    "index": 0,
                    "delta": {"provider_metadata": {"gateway": {"cost": "0.000011844"}}},
                    "finish_reason": "stop",
                }],
                "usage": {"prompt_tokens": 15, "completion_tokens": 28},
            })],
        );
        assert_eq!(costs(&events), [11_844_000]);
    }

    #[test]
    fn test_nothing_reported_is_no_cost() {
        for usage in [
            json!({"prompt_tokens": 1, "completion_tokens": 1}),
            // Another provider can use the name for something that is no amount.
            json!({"prompt_tokens": 1, "completion_tokens": 1, "cost": {"total_cost": 1}}),
            json!({"prompt_tokens": 1, "completion_tokens": 1, "cost": null}),
        ] {
            let chunk = json!({"choices": [], "usage": usage});
            for reader in [open_router_cost, x_ai_cost, vercel_ai_gateway_cost] {
                let events = map(reader, std::slice::from_ref(&chunk));
                assert_eq!(costs(&events), [0i64; 0]);
                assert_eq!(events.len(), 1, "the tokens are still counted");
            }
        }
        let unread = json!({"choices": [], "usage": {"cost": 1, "cost_in_usd_ticks": 1}});
        let mut mapper = ChatCompletionEventMapper::new();
        let chunk = serde_json::from_value::<ResponseStreamResult>(unread).expect("a chunk");
        let ResponseStreamResult::Ok(chunk) = chunk else {
            panic!("an error of the provider");
        };
        assert!(mapper.map_event(chunk).is_empty());
    }
}
