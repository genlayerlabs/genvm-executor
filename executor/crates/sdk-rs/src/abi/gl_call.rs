//! Message types for gl_call operations.
//!
//! This module defines the payload structures for all gl_call operations,
//! including web requests, LLM prompts, contract calls, and more.

use bytes::Bytes;
use genlayer_calldata::{Decode, Encode};
use serde::{Deserialize, Serialize};

use genlayer_calldata as calldata;

use crate::abi;
use crate::int_traits::u32_into_usize_comptime;

use super::consts as public_abi;
use super::fees;

/// Calldata `default` for the backward-compatible `use_balance` flag: an old
/// encoding without the key decodes as `false`.
fn default_false() -> bool {
    false
}

/// Calldata `default` for the backward-compatible optional `fee_params`: an old
/// encoding without the key decodes as `None`.
fn default_none<T>() -> Option<T> {
    None
}

/// Web module interface types for WebRender and WebRequest operations.
pub mod web_iface {
    use genlayer_calldata::{Decode, Encode};
    use serde::{Deserialize, Serialize};
    use std::collections::BTreeMap;

    /// Render mode for WebRender operations.
    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub enum RenderMode {
        #[serde(rename = "text")]
        #[calldata(rename = "text")]
        Text,
        #[serde(rename = "html")]
        #[calldata(rename = "html")]
        HTML,
        #[serde(rename = "screenshot")]
        #[calldata(rename = "screenshot")]
        Screenshot,
    }

    /// Duration to wait after page load before capturing content.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub enum WaitAfterLoaded {
        Seconds(u64),
        Millis(u64),
    }

    impl WaitAfterLoaded {
        pub fn as_secs_f64(&self) -> f64 {
            match self {
                WaitAfterLoaded::Seconds(s) => *s as f64,
                WaitAfterLoaded::Millis(ms) => *ms as f64 / 1000.0,
            }
        }
    }

    struct WaitAfterLoadedVisitor;

    impl serde::de::Visitor<'_> for WaitAfterLoadedVisitor {
        type Value = WaitAfterLoaded;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("expected string | null")
        }

        fn visit_none<E>(self) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(WaitAfterLoaded::Millis(0))
        }

        fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            if let Some(ms_str) = value.strip_suffix("ms") {
                let millis = ms_str.parse::<u64>().map_err(E::custom)?;
                Ok(WaitAfterLoaded::Millis(millis))
            } else if let Some(secs_str) = value.strip_suffix("s") {
                let seconds = secs_str.parse::<u64>().map_err(E::custom)?;
                Ok(WaitAfterLoaded::Seconds(seconds))
            } else {
                Err(E::invalid_value(
                    serde::de::Unexpected::Str(value),
                    &"expected a string ending with 's' or 'ms'",
                ))
            }
        }
    }

    impl<'de> serde::Deserialize<'de> for WaitAfterLoaded {
        fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_str(WaitAfterLoadedVisitor)
        }
    }

    impl serde::Serialize for WaitAfterLoaded {
        fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            match self {
                WaitAfterLoaded::Seconds(v) => {
                    let as_str = format!("{}s", v);
                    serializer.serialize_str(&as_str)
                }
                WaitAfterLoaded::Millis(v) => {
                    let as_str = format!("{}ms", v);
                    serializer.serialize_str(&as_str)
                }
            }
        }
    }

    pub(crate) fn encode_post_load_wait<W: genlayer_calldata::Writer>(
        val: &WaitAfterLoaded,
        enc: &mut genlayer_calldata::Encoder<W>,
    ) -> Result<(), W::Error> {
        let s = match val {
            WaitAfterLoaded::Seconds(v) => format!("{v}s"),
            WaitAfterLoaded::Millis(v) => format!("{v}ms"),
        };
        enc.push_str(&s)
    }

    pub(crate) fn decode_post_load_wait(
        val: genlayer_calldata::Value,
    ) -> Result<WaitAfterLoaded, genlayer_calldata::codec::DecodeError> {
        let genlayer_calldata::Value::Str(s) = val else {
            return Err(genlayer_calldata::codec::DecodeError::Unexpected(
                "expected string",
            ));
        };
        if let Some(ms_str) = s.strip_suffix("ms") {
            let millis = ms_str
                .parse::<u64>()
                .map_err(|e| genlayer_calldata::codec::DecodeError::UserError(Box::new(e)))?;
            Ok(WaitAfterLoaded::Millis(millis))
        } else if let Some(secs_str) = s.strip_suffix("s") {
            let seconds = secs_str
                .parse::<u64>()
                .map_err(|e| genlayer_calldata::codec::DecodeError::UserError(Box::new(e)))?;
            Ok(WaitAfterLoaded::Seconds(seconds))
        } else {
            Err(genlayer_calldata::codec::DecodeError::Unexpected(
                "expected string ending with 's' or 'ms'",
            ))
        }
    }

    fn default_none<T>() -> Option<T> {
        None
    }

    fn default_false() -> bool {
        false
    }

    /// Payload for WebRender operations.
    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub struct RenderPayload {
        pub mode: RenderMode,
        pub url: String,
        #[calldata(
            serialize_with = encode_post_load_wait,
            deserialize_with = decode_post_load_wait
        )]
        pub post_load_wait: WaitAfterLoaded,
    }

    /// HTTP request method for WebRequest operations.
    #[derive(Clone, PartialEq, Debug, Serialize, Deserialize, Encode, Decode)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub enum RequestMethod {
        GET,
        POST,
        HEAD,
        PUT,
        DELETE,
        OPTIONS,
        PATCH,
    }

    /// HTTP response from WebRequest or WebRender operations.
    #[derive(Clone, PartialEq, Debug, Serialize, Deserialize, Encode, Decode)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub struct Response {
        pub status: u16,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_btreemap_bytes))]
        pub headers: BTreeMap<String, bytes::Bytes>,

        #[serde(with = "serde_bytes")]
        #[calldata(
            serialize_with = genlayer_calldata::codec::as_bytes::serialize,
            deserialize_with = genlayer_calldata::codec::as_bytes::deserialize,
        )]
        pub body: Vec<u8>,
    }

    /// Payload for WebRequest operations.
    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub struct RequestPayload {
        pub method: RequestMethod,
        pub url: String,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_btreemap_bytes))]
        pub headers: BTreeMap<String, bytes::Bytes>,

        #[serde(with = "serde_bytes", default = "default_none")]
        #[calldata(
            default = default_none,
            serialize_with = genlayer_calldata::codec::as_bytes::serialize,
            deserialize_with = genlayer_calldata::codec::as_bytes::deserialize,
        )]
        pub body: Option<Vec<u8>>,
        #[serde(default = "default_false")]
        #[calldata(default = default_false)]
        pub sign: bool,
    }

    /// Payload for WebSocketConnect operations.
    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub struct WebSocketConnectPayload {
        pub url: String,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_btreemap_bytes))]
        pub headers: BTreeMap<String, bytes::Bytes>,
        /// Subprotocols to offer, most preferred first
        pub protocols: Vec<String>,
    }

    /// A message sent or received over a WebSocket.
    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub enum WebSocketMessage {
        #[serde(rename = "text")]
        #[calldata(rename = "text")]
        Text(String),
        #[serde(rename = "binary", with = "serde_bytes")]
        #[calldata(
            rename = "binary",
            serialize_with = genlayer_calldata::codec::as_bytes::serialize,
            deserialize_with = genlayer_calldata::codec::as_bytes::deserialize,
        )]
        Binary(Vec<u8>),
    }

    /// Payload for WebSocketSend operations.
    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub struct WebSocketSendPayload {
        pub socket: u64,
        pub message: WebSocketMessage,
    }

    /// Payload for WebSocketReceive operations.
    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub struct WebSocketReceivePayload {
        pub socket: u64,
        pub timeout_ms: u64,
    }

    /// Payload for WebSocketClose operations.
    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub struct WebSocketClosePayload {
        pub socket: u64,
    }
}

/// LLM module interface types for ExecPrompt and ExecPromptTemplate operations.
pub mod llm_iface {
    use genlayer_calldata::{Decode, Encode};
    use serde::{Deserialize, Serialize};

    /// Output format for LLM prompt responses.
    #[derive(Clone, Deserialize, Serialize, Encode, Decode, Copy, PartialEq, Eq, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub enum OutputFormat {
        #[serde(rename = "text")]
        #[calldata(rename = "text")]
        Text,
        #[serde(rename = "json")]
        #[calldata(rename = "json")]
        JSON,
    }

    fn default_text() -> OutputFormat {
        OutputFormat::Text
    }

    /// Payload for ExecPrompt operations.
    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub struct PromptPayload {
        #[serde(default = "default_text")]
        #[calldata(default = default_text)]
        pub response_format: OutputFormat,
        pub prompt: String,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_vec_bytes))]
        pub images: Vec<bytes::Bytes>,
    }

    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub struct PromptEqComparativePayload {
        pub leader_answer: String,
        pub validator_answer: String,
        pub principle: String,
    }

    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub struct PromptEqNonComparativeValidatorPayload {
        pub task: String,
        pub criteria: String,
        pub input: String,
        pub output: String,
    }

    #[derive(Clone, PartialEq, Serialize, Deserialize, Encode, Decode, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    pub struct PromptEqNonComparativeLeaderPayload {
        pub task: String,
        pub criteria: String,
        pub input: String,
    }

    /// Payload for ExecPromptTemplate operations.
    #[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
    #[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
    #[serde(tag = "template")]
    pub enum PromptTemplatePayload {
        EqComparative(PromptEqComparativePayload),
        EqNonComparativeValidator(PromptEqNonComparativeValidatorPayload),
        EqNonComparativeLeader(PromptEqNonComparativeLeaderPayload),
    }

    const TEMPLATE_TAG: &str = "template";

    impl<W: genlayer_calldata::Writer> genlayer_calldata::codec::Encode<W> for PromptTemplatePayload {
        type Error = W::Error;

        fn encode(&self, enc: &mut genlayer_calldata::Encoder<W>) -> Result<(), W::Error> {
            match self {
                // fields sorted: leader_answer, principle, template, validator_answer
                PromptTemplatePayload::EqComparative(p) => {
                    enc.start_map(4)?;
                    enc.push_map_k("leader_answer")?;
                    p.leader_answer.encode(enc)?;
                    enc.push_map_k("principle")?;
                    p.principle.encode(enc)?;
                    enc.push_map_k(TEMPLATE_TAG)?;
                    enc.push_str("EqComparative")?;
                    enc.push_map_k("validator_answer")?;
                    p.validator_answer.encode(enc)?;
                }
                // fields sorted: criteria, input, output, task, template
                PromptTemplatePayload::EqNonComparativeValidator(p) => {
                    enc.start_map(5)?;
                    enc.push_map_k("criteria")?;
                    p.criteria.encode(enc)?;
                    enc.push_map_k("input")?;
                    p.input.encode(enc)?;
                    enc.push_map_k("output")?;
                    p.output.encode(enc)?;
                    enc.push_map_k("task")?;
                    p.task.encode(enc)?;
                    enc.push_map_k(TEMPLATE_TAG)?;
                    enc.push_str("EqNonComparativeValidator")?;
                }
                // fields sorted: criteria, input, task, template
                PromptTemplatePayload::EqNonComparativeLeader(p) => {
                    enc.start_map(4)?;
                    enc.push_map_k("criteria")?;
                    p.criteria.encode(enc)?;
                    enc.push_map_k("input")?;
                    p.input.encode(enc)?;
                    enc.push_map_k("task")?;
                    p.task.encode(enc)?;
                    enc.push_map_k(TEMPLATE_TAG)?;
                    enc.push_str("EqNonComparativeLeader")?;
                }
            }
            Ok(())
        }
    }

    impl genlayer_calldata::codec::Decode for PromptTemplatePayload {
        fn decode<D: genlayer_calldata::codec::Deserializer>(
            deserializer: D,
        ) -> Result<Self, genlayer_calldata::codec::DecodeError> {
            use genlayer_calldata::Value;
            use genlayer_calldata::codec::{DecodeError, MapAccess, ValueDeserializer, Visitor};
            use std::collections::BTreeMap;

            struct V;
            impl Visitor for V {
                type Value = PromptTemplatePayload;

                fn visit_map<A: MapAccess>(
                    self,
                    _len: u64,
                    mut map: A,
                ) -> Result<PromptTemplatePayload, DecodeError> {
                    let mut entries = BTreeMap::<String, Value>::new();
                    while let Some((key, val)) = map.next_element::<Value>()? {
                        entries.insert(key.to_owned(), val);
                    }

                    let tag_val = entries
                        .remove(TEMPLATE_TAG)
                        .ok_or(DecodeError::FieldMissing(TEMPLATE_TAG))?;
                    let Value::Str(tag_str) = tag_val else {
                        return Err(DecodeError::Unexpected("expected string for template tag"));
                    };

                    match tag_str.as_str() {
                        "EqComparative" => {
                            let leader_answer = entries
                                .remove("leader_answer")
                                .ok_or(DecodeError::FieldMissing("leader_answer"))?;
                            let validator_answer = entries
                                .remove("validator_answer")
                                .ok_or(DecodeError::FieldMissing("validator_answer"))?;
                            let principle = entries
                                .remove("principle")
                                .ok_or(DecodeError::FieldMissing("principle"))?;
                            Ok(PromptTemplatePayload::EqComparative(
                                PromptEqComparativePayload {
                                    leader_answer: genlayer_calldata::codec::Decode::decode(
                                        ValueDeserializer(leader_answer),
                                    )?,
                                    validator_answer: genlayer_calldata::codec::Decode::decode(
                                        ValueDeserializer(validator_answer),
                                    )?,
                                    principle: genlayer_calldata::codec::Decode::decode(
                                        ValueDeserializer(principle),
                                    )?,
                                },
                            ))
                        }
                        "EqNonComparativeValidator" => {
                            let task = entries
                                .remove("task")
                                .ok_or(DecodeError::FieldMissing("task"))?;
                            let criteria = entries
                                .remove("criteria")
                                .ok_or(DecodeError::FieldMissing("criteria"))?;
                            let input = entries
                                .remove("input")
                                .ok_or(DecodeError::FieldMissing("input"))?;
                            let output = entries
                                .remove("output")
                                .ok_or(DecodeError::FieldMissing("output"))?;
                            Ok(PromptTemplatePayload::EqNonComparativeValidator(
                                PromptEqNonComparativeValidatorPayload {
                                    task: genlayer_calldata::codec::Decode::decode(
                                        ValueDeserializer(task),
                                    )?,
                                    criteria: genlayer_calldata::codec::Decode::decode(
                                        ValueDeserializer(criteria),
                                    )?,
                                    input: genlayer_calldata::codec::Decode::decode(
                                        ValueDeserializer(input),
                                    )?,
                                    output: genlayer_calldata::codec::Decode::decode(
                                        ValueDeserializer(output),
                                    )?,
                                },
                            ))
                        }
                        "EqNonComparativeLeader" => {
                            let task = entries
                                .remove("task")
                                .ok_or(DecodeError::FieldMissing("task"))?;
                            let criteria = entries
                                .remove("criteria")
                                .ok_or(DecodeError::FieldMissing("criteria"))?;
                            let input = entries
                                .remove("input")
                                .ok_or(DecodeError::FieldMissing("input"))?;
                            Ok(PromptTemplatePayload::EqNonComparativeLeader(
                                PromptEqNonComparativeLeaderPayload {
                                    task: genlayer_calldata::codec::Decode::decode(
                                        ValueDeserializer(task),
                                    )?,
                                    criteria: genlayer_calldata::codec::Decode::decode(
                                        ValueDeserializer(criteria),
                                    )?,
                                    input: genlayer_calldata::codec::Decode::decode(
                                        ValueDeserializer(input),
                                    )?,
                                },
                            ))
                        }
                        other => Err(DecodeError::UnknownVariant {
                            got: other.to_owned(),
                            expected: "EqComparative, EqNonComparativeValidator, EqNonComparativeLeader",
                        }),
                    }
                }
            }

            deserializer.deserialize(V)
        }
    }
}

/// When to execute a posted message or deploy a contract.
#[derive(Clone, Deserialize, Serialize, Encode, Decode, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
pub enum On {
    #[serde(rename = "finalized")]
    #[calldata(rename = "finalized")]
    Finalized,
    #[serde(rename = "decided")]
    #[calldata(rename = "decided")]
    Decided,
}

#[derive(Clone, PartialEq, Eq, Debug, Encode)]
#[calldata(untagged)]
#[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
pub enum Descendants {
    Open(
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_u256))]
        primitive_types::U256,
    ),
    Pinned(Vec<AllocationNode>),
}

impl calldata::codec::Decode for Descendants {
    fn decode<D: calldata::codec::Deserializer>(
        deserializer: D,
    ) -> Result<Self, calldata::codec::DecodeError> {
        use calldata::codec::{
            Decode, DecodeError, Deserializer, SeqAccess, ValueDeserializer, Visitor,
        };

        struct V;
        impl Visitor for V {
            type Value = Descendants;

            fn visit_bigint(self, value: &num_bigint::BigInt) -> Result<Self::Value, DecodeError> {
                primitive_types::U256::decode(ValueDeserializer(calldata::Value::Number(
                    value.clone(),
                )))
                .map(Descendants::Open)
            }

            fn visit_seq<A: SeqAccess>(self, len: u64, seq: A) -> Result<Self::Value, DecodeError> {
                struct Sequence<A>(u64, A);
                impl<A: SeqAccess> Deserializer for Sequence<A> {
                    fn deserialize<V: Visitor>(self, visitor: V) -> Result<V::Value, DecodeError> {
                        visitor.visit_seq(self.0, self.1)
                    }
                }
                calldata::LenLimitedVec::<1024, AllocationNode>::decode(Sequence(len, seq))
                    .map(|nodes| Descendants::Pinned(nodes.into_inner()))
            }
        }
        deserializer.deserialize(V)
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Encode, Decode)]
#[calldata(untagged)]
#[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
pub enum AllocationNode {
    Internal(InternalAllocation),
    External(ExternalAllocation),
}

#[derive(Clone, PartialEq, Eq, Debug, Encode, Decode)]
#[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
pub struct InternalAllocation {
    #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_u256))]
    pub parent_index: primitive_types::U256,
    pub recipient: calldata::Address,
    pub call_key: abi::CallKey,
    #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_u256))]
    pub budget: primitive_types::U256,
    pub fee_params: fees::InternalMessageParams,
    pub on: On,
}

#[derive(Clone, PartialEq, Eq, Debug, Encode, Decode)]
#[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
pub struct ExternalAllocation {
    #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_u256))]
    pub parent_index: primitive_types::U256,
    pub recipient: calldata::Address,
    pub call_key: abi::CallKey,
    #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_u256))]
    pub budget: primitive_types::U256,
    pub fee_params: fees::ExternalMessageParams,
}

fn encode_storage_view<W: calldata::Writer>(
    view: &public_abi::StorageView,
    enc: &mut calldata::Encoder<W>,
) -> Result<(), W::Error> {
    enc.push_u64(view.value().into())
}

fn decode_storage_view(
    val: calldata::Value,
) -> Result<public_abi::StorageView, calldata::codec::DecodeError> {
    let calldata::Value::Number(n) = val else {
        return Err(calldata::codec::DecodeError::Unexpected("expected number"));
    };
    let v: u8 = <u8 as TryFrom<&num_bigint::BigInt>>::try_from(&n).map_err(|_| {
        calldata::codec::DecodeError::OutOfRange {
            value: calldata::elide::bigint(&n),
            target: "StorageView",
        }
    })?;
    public_abi::StorageView::try_from(v).map_err(|_| calldata::codec::DecodeError::OutOfRange {
        value: v.to_string(),
        target: "StorageView",
    })
}

/// What happens to the changes a sandbox child made when it does not return.
#[derive(Clone, Deserialize, Serialize, Encode, Decode, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
pub enum ChangesOnError {
    /// The caller keeps them, exactly as it keeps the ones it made itself
    #[serde(rename = "inherit")]
    #[calldata(rename = "inherit")]
    Inherit,
}

/// Payload for Trace operations.
#[derive(Clone, PartialEq, Deserialize, Serialize, calldata::Encode, calldata::Decode, Debug)]
#[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
pub enum TracePayload {
    /// Log a debug message with timing information.
    Message(String),
    /// Get elapsed execution time in microseconds.
    RuntimeMicroseconds,
}

/// All available gl_call message types.
///
/// Each variant corresponds to a specific blockchain operation that can be
/// invoked via the [`super::wasi::gl_call`] function.
#[allow(clippy::enum_variant_names, deprecated)]
#[derive(PartialEq, Debug, calldata::Encode, calldata::Decode)]
#[cfg_attr(feature = "fuzzing", derive(arbitrary::Arbitrary))]
pub enum Message {
    ExternalCall {
        address: calldata::Address,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_bytes))]
        calldata: Bytes,
    },
    CallContract {
        address: calldata::Address,
        calldata: abi::entry::MainCallData,
        #[calldata(
            serialize_with = encode_storage_view,
            deserialize_with = decode_storage_view
        )]
        storage_view: public_abi::StorageView,
        /// Take a VM error from the callee as a result instead of re-raising
        /// it. Never applies to a fatal one: that is precisely an outcome the
        /// callee marked as not catchable.
        #[calldata(default = default_false)]
        catch_vm_error: bool,
    },

    EmitExternalMessage {
        address: calldata::Address,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_bytes))]
        calldata: Bytes,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_u256))]
        value: primitive_types::U256,
    },
    EmitInternalMessage {
        address: calldata::Address,
        calldata: abi::entry::MainCallData,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_u256))]
        value: primitive_types::U256,
        on: On,
        /// Chain `useBalance`: fund this message's fee from the emitting
        /// contract's balance instead of the sender's prefunded pool. Requires
        /// `fee_params` and the `can_use_balance_for_message_fees` permission.
        #[calldata(default = default_false)]
        use_balance: bool,
        /// Guest-supplied fee params GenVM meters the (balance-funded) fee from;
        /// only honored when `use_balance` is set.
        #[calldata(default = default_none)]
        fee_params: Option<fees::InternalMessageParams>,
        /// Descendant funding policy for the emitted child
        #[calldata(default = default_none)]
        descendants: Option<Descendants>,
    },
    EmitInternalDeployMessage {
        calldata: abi::entry::MainDeployData,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_bytes))]
        code: Bytes,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_u256))]
        value: primitive_types::U256,
        on: On,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_u256))]
        salt_nonce: primitive_types::U256,
        /// Chain `useBalance` for the deploy message; see `EmitInternalMessage::use_balance`.
        #[calldata(default = default_false)]
        use_balance: bool,
        /// Guest fee params for the balance-funded deploy; see `EmitInternalMessage::fee_params`.
        #[calldata(default = default_none)]
        fee_params: Option<fees::InternalMessageParams>,
        /// Descendant funding policy for the emitted child
        #[calldata(default = default_none)]
        descendants: Option<Descendants>,
    },
    EmitEvent {
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_limited_vec_bytes))]
        topics: calldata::LenLimitedVec<
            { u32_into_usize_comptime(abi::consts::EVENT_MAX_TOPICS) },
            Bytes,
        >,
        blob: calldata::unparsed::Maybe<calldata::Map<calldata::Value>>,
    },

    RunNondet {
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_bytes))]
        data_leader: Bytes,
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_bytes))]
        data_validator: Bytes,
        /// Runner to execute in the nondet block, as a full runner id. `None`
        /// (old SDKs) runs the parent's `contract`; a `custom:<hash>` must be
        /// visible to the parent and is auto-granted to the child.
        #[calldata(default = default_none)]
        runner: Option<String>,
        /// Custom runners visible to the nondet child, each a full `custom:<hash>`
        /// id. `None` inherits the parent's entire set (a behavior change: nondet
        /// blocks used to start empty); `Some(list)` grants exactly that subset.
        #[calldata(default = default_none)]
        custom_runners: Option<calldata::LenLimitedVec<512, String>>,
        /// Take a VM error from the callee as a result instead of re-raising
        /// it. Never applies to a fatal one: that is precisely an outcome the
        /// callee marked as not catchable.
        #[calldata(default = default_false)]
        catch_vm_error: bool,
    },

    Sandbox {
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_bytes))]
        data: Bytes,

        runner: String,

        allow_write_storage: bool,
        allow_send_messages: bool,
        /// Custom runners visible to the sandbox child, each a full `custom:<hash>`
        /// id. `None` inherits the parent's entire set; `Some(list)` grants exactly
        /// that subset (every element must be in the parent's set).
        #[calldata(default = default_none)]
        custom_runners: Option<calldata::LenLimitedVec<512, String>>,
        /// Fate of the changes the child made when it ends in an error.
        changes_on_error: ChangesOnError,
    },

    RegisterRunner {
        #[cfg_attr(feature = "fuzzing", arbitrary(with = crate::abi::arb::arb_bytes))]
        code: Bytes,
    },

    MapFile {
        runner: String,
        path_in_runner: String,
        path_in_vfs: String,
    },

    WebRender(web_iface::RenderPayload),
    WebRequest(web_iface::RequestPayload),
    WebSocketConnect(web_iface::WebSocketConnectPayload),
    WebSocketSend(web_iface::WebSocketSendPayload),
    WebSocketReceive(web_iface::WebSocketReceivePayload),
    WebSocketClose(web_iface::WebSocketClosePayload),
    ExecPrompt(llm_iface::PromptPayload),
    ExecPromptTemplate(llm_iface::PromptTemplatePayload),

    UserError(calldata::unparsed::Maybe<calldata::Value>),
    Return(calldata::unparsed::Maybe<calldata::Value>),

    Trace(TracePayload),

    /// Cooperative yield. Currently a no-op; reserved for future use in
    /// waiting loops.
    Yield,

    /// Get the current timestamp as seconds since the Unix epoch.
    ///
    /// In [deterministic mode](super) returns the transaction timestamp; in
    /// non-deterministic mode returns the real wall-clock time.
    GetTimestamp,
}
