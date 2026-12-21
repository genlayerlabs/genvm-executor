#[path = "message_bucket_test.rs"]
mod message_buckets;

use super::descendant_grant::{
    encode_grant, prepare_descendants, AllocationFeeParams, FlatAllocation, Grant, GrantPolicy,
    GrantValidationError, ROOT_PARENT,
};
use super::message::{
    external_allocation_candidates, next_message_is_first, resolve_internal_allocation,
    validate_balance_fee, FEE_PARAM_COUNT_BITS, FEE_PARAM_PRICE_BITS,
};
use super::run::{
    call_contract_route, charge_nondet_output, derive_call_contract_permissions,
    leader_outcome_for_publication, leader_proposal_for_validation, nested_run_ok,
    parse_leader_result, preflight_nondet_output_fees, preflight_nondet_output_ram,
    reserve_nondet_output, strip_vm_error_detail, validate_leader_output_after_caps,
    CallContractRoute, LeaderProposal, NondetOutput,
};
use super::*;
use generated::genlayer_sdk::GenlayerSdk as _;
use genvm_common::Bytes32Hash;
use primitive_types::U256;

fn valid_params() -> abi::fees::InternalMessageParams {
    abi::fees::InternalMessageParams {
        leader_time_units_allocation: U256::from(5),
        validator_time_units_allocation: U256::from(5),
        execution_budget_per_round: U256::from(1024),
        rotations: vec![U256::from(4); 5],
        max_price_gen_per_time_unit: U256::from(2),
        storage_fee_max_gas_price: U256::from(20),
        receipt_fee_max_gas_price: U256::from(20),
    }
}

fn grant_params() -> abi::fees::InternalMessageParams {
    abi::fees::InternalMessageParams {
        leader_time_units_allocation: U256::from(5),
        validator_time_units_allocation: U256::from(10),
        execution_budget_per_round: U256::from_dec_str("100000000000000000").unwrap(),
        rotations: vec![U256::zero()],
        max_price_gen_per_time_unit: U256::one(),
        storage_fee_max_gas_price: U256::from_dec_str("1000000000000000000").unwrap(),
        receipt_fee_max_gas_price: U256::from_dec_str("1000000000000000000").unwrap(),
    }
}

fn grant_address(last: u8) -> calldata::Address {
    let mut raw = [0; 20];
    raw[19] = last;
    calldata::Address::from(raw)
}

fn vector_payload(name: &str) -> Vec<u8> {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("testdata/descendant-grant-vectors.json")).unwrap();
    let payload = fixture["validVectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|vector| vector["name"] == name)
        .unwrap()["payloadHex"]
        .as_str()
        .unwrap();
    hex::decode(payload.strip_prefix("0x").unwrap()).unwrap()
}

fn internal_flat(
    parent_index: U256,
    last: u8,
    budget: &str,
    on_acceptance: bool,
) -> FlatAllocation {
    FlatAllocation {
        on_acceptance,
        parent_index,
        recipient: grant_address(last),
        call_key: abi::CallKey::DEPLOY,
        budget: U256::from_dec_str(budget).unwrap(),
        fee_params: AllocationFeeParams::Internal(grant_params()),
    }
}

fn internal_allocation(
    last: u8,
    budget: u64,
    on: gl_call::On,
    parent_index: U256,
) -> gl_call::AllocationNode {
    gl_call::AllocationNode::Internal(gl_call::InternalAllocation {
        recipient: grant_address(last),
        call_key: abi::CallKey::DEPLOY,
        budget: U256::from(budget),
        fee_params: grant_params(),
        on,
        parent_index,
    })
}

fn external_allocation_node(budget: U256) -> gl_call::AllocationNode {
    gl_call::AllocationNode::External(gl_call::ExternalAllocation {
        parent_index: ROOT_PARENT,
        recipient: grant_address(0x33),
        call_key: abi::CallKey([7; 32]),
        budget,
        fee_params: abi::fees::ExternalMessageParams {
            gas_limit: U256::from(20),
            max_gas_price: U256::from(10),
        },
    })
}

fn prepare(
    descendants: Option<gl_call::Descendants>,
) -> Result<super::descendant_grant::PreparedGrant, GrantValidationError> {
    prepare_descendants(&grant_params(), descendants, 5, U256::zero(), |_| {
        Ok(U256::from(10))
    })
}

#[test]
fn descendant_grant_depth_matches_pinned_limit() {
    for (length, limit, admitted) in [
        (5, 5, true),
        (6, 5, false),
        (3, 3, true),
        (4, 3, false),
        (1, 0, false),
    ] {
        let nodes = (0..length)
            .map(|index| {
                internal_allocation(
                    index as u8,
                    10 * (length - index),
                    gl_call::On::Finalized,
                    if index == 0 {
                        ROOT_PARENT
                    } else {
                        U256::from(index - 1)
                    },
                )
            })
            .collect();
        let result = prepare_descendants(
            &grant_params(),
            Some(gl_call::Descendants::Pinned(nodes)),
            limit,
            U256::zero(),
            |_| Ok(U256::from(10)),
        );
        assert_eq!(
            result.is_ok(),
            admitted,
            "length={length}, limit={limit}: {result:?}"
        );
    }
}

#[test]
fn descendant_grant_domain_matches_consensus_vector() {
    use sha3::Digest as _;

    let expected =
        hex::decode("5f77181a28fb88dd0597390f852a7f174bad95303defeefb5ba806aaa3ef64fb").unwrap();
    assert_eq!(
        sha3::Keccak256::digest(b"genlayer.contract-descendant-grant").as_slice(),
        expected
    );
}

#[test]
fn descendant_grant_closed_and_open_match_vectors() {
    let closed = Grant {
        policy: GrantPolicy::Closed,
        budget: U256::zero(),
        allocations: vec![],
    };
    assert_eq!(encode_grant(&closed), vector_payload("closed-explicit"));

    let open = Grant {
        policy: GrantPolicy::Open,
        budget: U256::from_dec_str("300000000000000000").unwrap(),
        allocations: vec![],
    };
    assert_eq!(encode_grant(&open), vector_payload("open-explicit"));
}

#[test]
fn descendant_grant_single_internal_matches_vector() {
    let grant = Grant {
        policy: GrantPolicy::Pinned,
        budget: U256::from_dec_str("300000000000000000").unwrap(),
        allocations: vec![internal_flat(
            ROOT_PARENT,
            0x11,
            "300000000000000000",
            false,
        )],
    };
    assert_eq!(
        encode_grant(&grant),
        vector_payload("pinned-single-internal")
    );
}

#[test]
fn descendant_grant_nested_mixed_matches_vector() {
    let mut call_key = [0; 32];
    call_key.copy_from_slice(
        &hex::decode("b9ee2e14f00c68d60911d6c13db158044bd494f772f7785c2f108fdeb2949f81").unwrap(),
    );
    let grant = Grant {
        policy: GrantPolicy::Pinned,
        budget: U256::from_dec_str("600200000000000000").unwrap(),
        allocations: vec![
            internal_flat(ROOT_PARENT, 0x11, "600000000000000000", false),
            internal_flat(U256::zero(), 0x22, "200000000000000000", true),
            FlatAllocation {
                on_acceptance: false,
                parent_index: ROOT_PARENT,
                recipient: grant_address(0x33),
                call_key: abi::CallKey(call_key),
                budget: U256::from_dec_str("200000000000000").unwrap(),
                fee_params: AllocationFeeParams::External(abi::fees::ExternalMessageParams {
                    gas_limit: U256::from(200_000),
                    max_gas_price: U256::from(1_000_000_000),
                }),
            },
        ],
    };
    assert_eq!(
        encode_grant(&grant),
        vector_payload("pinned-nested-internal-and-external-root")
    );
}

#[test]
fn descendant_grant_closed_forms_emit_no_bytes() {
    for descendants in [
        None,
        Some(gl_call::Descendants::Open(U256::zero())),
        Some(gl_call::Descendants::Pinned(vec![])),
    ] {
        let prepared = prepare(descendants).unwrap();
        assert_eq!(prepared.budget, U256::zero());
        assert!(prepared.subtree.is_empty());
    }
}

#[test]
fn descendant_grant_rejects_more_than_twenty_four_nodes() {
    let roots = (0..25)
        .map(|last| internal_allocation(last, 10, gl_call::On::Finalized, ROOT_PARENT))
        .collect();
    let result = prepare(Some(gl_call::Descendants::Pinned(roots)));
    assert!(matches!(result, Err(GrantValidationError::Tree)));
}

#[test]
fn descendant_grant_accepts_a_twenty_four_node_chain_when_host_allows_it() {
    let nodes = (0..24u8)
        .map(|index| {
            internal_allocation(
                index,
                u64::from(24 - index) * 10,
                gl_call::On::Finalized,
                if index == 0 {
                    ROOT_PARENT
                } else {
                    U256::from(index - 1)
                },
            )
        })
        .collect();
    let prepared = prepare_descendants(
        &grant_params(),
        Some(gl_call::Descendants::Pinned(nodes)),
        24,
        U256::zero(),
        |_| Ok(U256::from(10)),
    )
    .unwrap();
    assert_eq!(prepared.budget, U256::from(240));
}

#[test]
fn descendant_grant_rejects_duplicate_siblings_regardless_of_phase() {
    let mut duplicate = match internal_allocation(1, 10, gl_call::On::Finalized, ROOT_PARENT) {
        gl_call::AllocationNode::Internal(node) => node,
        _ => unreachable!(),
    };
    duplicate.on = gl_call::On::Decided;
    let roots = vec![
        internal_allocation(1, 10, gl_call::On::Finalized, ROOT_PARENT),
        gl_call::AllocationNode::Internal(duplicate),
    ];
    let result = prepare(Some(gl_call::Descendants::Pinned(roots)));
    assert!(matches!(result, Err(GrantValidationError::Tree)));
}

#[test]
fn descendant_grant_rejects_external_child() {
    let root = internal_allocation(1, 210, gl_call::On::Finalized, ROOT_PARENT);
    let mut child = external_allocation_node(U256::from(200));
    let gl_call::AllocationNode::External(node) = &mut child else {
        unreachable!()
    };
    node.parent_index = U256::zero();
    let result = prepare(Some(gl_call::Descendants::Pinned(vec![root, child])));
    assert!(matches!(result, Err(GrantValidationError::Tree)));
}

#[test]
fn descendant_grant_rejects_self_forward_and_out_of_range_parents() {
    for parent_index in [U256::zero(), U256::one(), U256::MAX - U256::one()] {
        let result = prepare(Some(gl_call::Descendants::Pinned(vec![
            internal_allocation(1, 10, gl_call::On::Finalized, parent_index),
        ])));
        assert!(
            matches!(result, Err(GrantValidationError::Tree)),
            "unexpected result: {result:?}"
        );
    }
}

#[test]
fn descendant_grant_rejects_children_of_external_nodes() {
    let result = prepare(Some(gl_call::Descendants::Pinned(vec![
        external_allocation_node(U256::from(200)),
        internal_allocation(1, 10, gl_call::On::Finalized, U256::zero()),
    ])));
    assert!(
        matches!(result, Err(GrantValidationError::Tree)),
        "unexpected result: {result:?}"
    );
}

#[test]
fn descendant_grant_preserves_non_preorder_indices() {
    let nodes = vec![
        internal_allocation(1, 20, gl_call::On::Finalized, ROOT_PARENT),
        external_allocation_node(U256::from(200)),
        internal_allocation(2, 10, gl_call::On::Finalized, U256::zero()),
    ];
    let prepared = prepare(Some(gl_call::Descendants::Pinned(nodes))).unwrap();
    let expected = Grant {
        policy: GrantPolicy::Pinned,
        budget: U256::from(220),
        allocations: vec![
            internal_flat(ROOT_PARENT, 1, "20", false),
            FlatAllocation {
                on_acceptance: false,
                parent_index: ROOT_PARENT,
                recipient: grant_address(0x33),
                call_key: abi::CallKey([7; 32]),
                budget: U256::from(200),
                fee_params: AllocationFeeParams::External(abi::fees::ExternalMessageParams {
                    gas_limit: U256::from(20),
                    max_gas_price: U256::from(10),
                }),
            },
            internal_flat(U256::zero(), 2, "10", false),
        ],
    };
    assert_eq!(prepared.subtree, encode_grant(&expected));
}

#[test]
fn descendant_grant_rejects_invalid_internal_fee_shapes() {
    let mut invalid = grant_params();
    invalid.leader_time_units_allocation = U256::zero();
    let gl_call::AllocationNode::Internal(mut node) =
        internal_allocation(1, 10, gl_call::On::Finalized, ROOT_PARENT)
    else {
        unreachable!()
    };
    node.fee_params = invalid;
    let result = prepare(Some(gl_call::Descendants::Pinned(vec![
        gl_call::AllocationNode::Internal(node),
    ])));
    assert!(matches!(result, Err(GrantValidationError::Inval)));

    let gl_call::AllocationNode::Internal(mut oversized) =
        internal_allocation(1, 10, gl_call::On::Finalized, ROOT_PARENT)
    else {
        unreachable!()
    };
    oversized.fee_params.rotations = vec![U256::zero(); 23];
    let result = prepare(Some(gl_call::Descendants::Pinned(vec![
        gl_call::AllocationNode::Internal(oversized),
    ])));
    assert!(matches!(result, Err(GrantValidationError::Inval)));
}

#[test]
fn descendant_grant_accepts_twenty_two_rotations_and_rejects_twenty_three() {
    let make_root = |rotation_count| {
        let gl_call::AllocationNode::Internal(mut node) =
            internal_allocation(1, 10, gl_call::On::Finalized, ROOT_PARENT)
        else {
            unreachable!()
        };
        node.fee_params.rotations = vec![U256::zero(); rotation_count];
        gl_call::AllocationNode::Internal(node)
    };

    prepare(Some(gl_call::Descendants::Pinned(vec![make_root(22)]))).unwrap();
    let result = prepare(Some(gl_call::Descendants::Pinned(vec![make_root(23)])));
    assert!(matches!(result, Err(GrantValidationError::Inval)));
}

#[test]
fn descendant_grant_rejects_zero_budget_nodes_at_any_depth() {
    let cases = [
        vec![internal_allocation(
            1,
            0,
            gl_call::On::Finalized,
            ROOT_PARENT,
        )],
        vec![external_allocation_node(U256::zero())],
        vec![
            internal_allocation(1, 10, gl_call::On::Finalized, ROOT_PARENT),
            internal_allocation(2, 0, gl_call::On::Finalized, U256::zero()),
        ],
    ];

    for nodes in cases {
        let result = prepare(Some(gl_call::Descendants::Pinned(nodes)));
        assert!(matches!(result, Err(GrantValidationError::Budget)));
    }
}

#[test]
fn descendant_grant_rejects_invalid_external_budget() {
    let zero = prepare(Some(gl_call::Descendants::Pinned(vec![
        external_allocation_node(U256::zero()),
    ])));
    assert!(matches!(zero, Err(GrantValidationError::Budget)));

    for budget in [U256::from(199), U256::MAX] {
        let result = prepare(Some(gl_call::Descendants::Pinned(vec![
            external_allocation_node(budget),
        ])));
        assert!(matches!(result, Err(GrantValidationError::External)));
    }
}

#[test]
fn descendant_grant_external_gas_limit_matches_pinned_floor() {
    for (floor, admitted) in [
        (U256::zero(), true),
        (U256::from(20), true),
        (U256::from(21), false),
        (U256::MAX, false),
    ] {
        let result = prepare_descendants(
            &grant_params(),
            Some(gl_call::Descendants::Pinned(vec![
                external_allocation_node(U256::from(200)),
            ])),
            5,
            floor,
            |_| Ok(U256::from(10)),
        );
        if admitted {
            assert!(result.is_ok(), "floor={floor}: {result:?}");
        } else {
            assert!(
                matches!(result, Err(GrantValidationError::External)),
                "floor={floor}: {result:?}"
            );
        }
    }
}

#[test]
fn descendant_grant_rejects_insufficient_internal_budget() {
    let result = prepare(Some(gl_call::Descendants::Pinned(vec![
        internal_allocation(1, 9, gl_call::On::Finalized, ROOT_PARENT),
    ])));
    assert!(matches!(result, Err(GrantValidationError::Budget)));
}

#[test]
fn descendant_grant_accepts_exact_required_internal_budget() {
    let prepared = prepare(Some(gl_call::Descendants::Pinned(vec![
        internal_allocation(1, 10, gl_call::On::Finalized, ROOT_PARENT),
    ])))
    .unwrap();
    assert_eq!(prepared.budget, U256::from(10));
}

#[test]
fn descendant_grant_allows_the_same_key_under_different_parents() {
    let roots = vec![
        internal_allocation(1, 20, gl_call::On::Finalized, ROOT_PARENT),
        internal_allocation(2, 20, gl_call::On::Finalized, ROOT_PARENT),
        internal_allocation(3, 10, gl_call::On::Finalized, U256::zero()),
        internal_allocation(3, 10, gl_call::On::Finalized, U256::one()),
    ];

    let prepared = prepare(Some(gl_call::Descendants::Pinned(roots))).unwrap();
    assert_eq!(prepared.budget, U256::from(40));
}

#[test]
fn descendant_grant_decided_root_uses_enclosing_appeal_multiplier() {
    let mut enclosing = grant_params();
    enclosing.rotations.push(U256::zero());
    let descendants = Some(gl_call::Descendants::Pinned(vec![internal_allocation(
        1,
        19,
        gl_call::On::Decided,
        ROOT_PARENT,
    )]));
    let result = prepare_descendants(&enclosing, descendants, 5, U256::zero(), |_| {
        Ok(U256::from(10))
    });
    assert!(matches!(result, Err(GrantValidationError::Budget)));
}

#[test]
fn descendant_grant_budget_is_sum_of_roots_and_payload_is_bounded() {
    let roots = (0..24)
        .map(|last| {
            let mut node = match internal_allocation(last, 10, gl_call::On::Finalized, ROOT_PARENT)
            {
                gl_call::AllocationNode::Internal(node) => node,
                _ => unreachable!(),
            };
            node.fee_params.rotations = vec![U256::zero(); 22];
            gl_call::AllocationNode::Internal(node)
        })
        .collect();
    let prepared = prepare(Some(gl_call::Descendants::Pinned(roots))).unwrap();
    assert_eq!(prepared.budget, U256::from(240));
    assert_eq!(prepared.subtree.len(), 31_712);
}

#[test]
fn descendant_grant_rejects_budget_arithmetic_overflow() {
    let gl_call::AllocationNode::Internal(mut max_root) =
        internal_allocation(1, 1, gl_call::On::Finalized, ROOT_PARENT)
    else {
        unreachable!()
    };
    max_root.budget = U256::MAX;
    let root_sum = prepare(Some(gl_call::Descendants::Pinned(vec![
        gl_call::AllocationNode::Internal(max_root),
        internal_allocation(2, 1, gl_call::On::Finalized, ROOT_PARENT),
    ])));
    assert!(matches!(root_sum, Err(GrantValidationError::Budget)));

    let child = internal_allocation(2, 1, gl_call::On::Finalized, U256::zero());
    let gl_call::AllocationNode::Internal(mut parent) =
        internal_allocation(1, 1, gl_call::On::Finalized, ROOT_PARENT)
    else {
        unreachable!()
    };
    parent.budget = U256::MAX;
    let mut quotes = [U256::MAX, U256::one()].into_iter();
    let primary_and_children = prepare_descendants(
        &grant_params(),
        Some(gl_call::Descendants::Pinned(vec![
            gl_call::AllocationNode::Internal(parent),
            child,
        ])),
        5,
        U256::zero(),
        |_| Ok(quotes.next().unwrap()),
    );
    assert!(matches!(
        primary_and_children,
        Err(GrantValidationError::Budget)
    ));

    let gl_call::AllocationNode::Internal(mut decided) =
        internal_allocation(1, 1, gl_call::On::Decided, ROOT_PARENT)
    else {
        unreachable!()
    };
    decided.budget = U256::MAX;
    let mut enclosing = grant_params();
    enclosing.rotations.push(U256::zero());
    let decided_multiplier = prepare_descendants(
        &enclosing,
        Some(gl_call::Descendants::Pinned(vec![
            gl_call::AllocationNode::Internal(decided),
        ])),
        5,
        U256::zero(),
        |_| Ok(U256::MAX / U256::from(2) + U256::one()),
    );
    assert!(matches!(
        decided_multiplier,
        Err(GrantValidationError::Budget)
    ));

    let mut external = external_allocation_node(U256::MAX);
    let gl_call::AllocationNode::External(node) = &mut external else {
        unreachable!()
    };
    node.fee_params.gas_limit = U256::MAX;
    node.fee_params.max_gas_price = U256::from(2);
    let external_unit = prepare(Some(gl_call::Descendants::Pinned(vec![external])));
    assert!(matches!(external_unit, Err(GrantValidationError::External)));
}

pub(super) fn errno(e: generated::types::Error) -> generated::types::Errno {
    e.downcast().expect("expected a plain errno, got a trap")
}

fn nondet_fees_with_delta(total: u64, nondet_delta: &str) -> rt::fees::DataLimit {
    let bucket = |delta: &str| crate::config::FeesBucketConfig {
        buckets: vec![symbol_table::GlobalSymbol::from("test")],
        subtract_on_start_expr: "0".to_owned(),
        delta_expr: delta.to_owned(),
    };
    rt::fees::DataLimit::new(
        std::collections::HashMap::from([("test".to_owned(), U256::from(total))]),
        crate::config::FeesConfig {
            expr_prelude: String::new(),
            storage: bucket("\\attrs = 0"),
            message_receipt: bucket("\\attrs = 0"),
            nondet_output: bucket(nondet_delta),
            message_fee: bucket("\\attrs = 0"),
            event: bucket("\\attrs = 0"),
        },
        Default::default(),
    )
    .unwrap()
}

fn nondet_fees(total: u64) -> rt::fees::DataLimit {
    nondet_fees_with_delta(total, "\\attrs = attrs.outputLength")
}

fn emission_fees() -> crate::config::FeesConfig {
    let bucket = |delta: &str| crate::config::FeesBucketConfig {
        buckets: vec![symbol_table::GlobalSymbol::from("test")],
        subtract_on_start_expr: "0".to_owned(),
        delta_expr: delta.to_owned(),
    };
    crate::config::FeesConfig {
        expr_prelude: String::new(),
        storage: bucket("\\attrs = 0"),
        message_receipt: bucket("\\attrs = 1"),
        nondet_output: bucket("\\attrs = 0"),
        message_fee: bucket("\\attrs = 1"),
        event: bucket("\\attrs = 1"),
    }
}

fn external_message_allocation() -> genvm_modules_interfaces::fees::MessageAllocationNode {
    genvm_modules_interfaces::fees::MessageAllocationNode {
        recipient: None,
        call_key: None,
        budget: Some(U256::from(100)),
        on: genvm_modules_interfaces::On::Finalized,
        fee_params: genvm_modules_interfaces::fees::MessageAllocationNodeParams::External(
            genvm_modules_interfaces::fees::ExternalMessageParams {
                gas_limit: U256::zero(),
                max_gas_price: U256::zero(),
            },
        ),
        children_budget: U256::zero(),
        subtree: bytes::Bytes::new(),
    }
}

fn internal_message_allocation() -> genvm_modules_interfaces::fees::MessageAllocationNode {
    genvm_modules_interfaces::fees::MessageAllocationNode {
        recipient: None,
        call_key: None,
        budget: Some(U256::from(100)),
        on: genvm_modules_interfaces::On::Finalized,
        fee_params: genvm_modules_interfaces::fees::MessageAllocationNodeParams::Internal(
            Arc::new(genvm_modules_interfaces::fees::InternalMessageParams {
                leader_timeunits_allocation: U256::one(),
                validator_timeunits_allocation: U256::one(),
                execution_budget_per_round: U256::one(),
                rotations: vec![U256::one()],
                max_price_gen_per_time_unit: U256::one(),
                storage_fee_max_gas_price: U256::one(),
                receipt_fee_max_gas_price: U256::one(),
            }),
        ),
        children_budget: U256::zero(),
        subtree: bytes::Bytes::new(),
    }
}

#[test]
fn internal_allocation_prefers_exact_key_over_earlier_wildcard() {
    let recipient = calldata::Address::from([7; 20]);
    let call_key = genvm_modules_interfaces::abi_stub::CallKey([8; 32]);
    let mut wildcard = internal_message_allocation();
    wildcard.recipient = Some(recipient);
    wildcard.budget = Some(U256::one());
    let mut exact = wildcard.clone();
    exact.call_key = Some(call_key);
    exact.budget = Some(U256::from(2));
    let nodes = vec![wildcard, exact];

    let (matched, _) = resolve_internal_allocation(
        &nodes,
        genvm_modules_interfaces::On::Finalized,
        recipient,
        call_key,
    )
    .expect("exact allocation should match");

    assert_eq!(nodes[matched].budget, Some(U256::from(2)));
}

#[test]
fn internal_zero_remaining_exact_shadows_funded_wildcard() {
    let recipient = calldata::Address::from([7; 20]);
    let call_key = genvm_modules_interfaces::abi_stub::CallKey([8; 32]);
    let mut wildcard = internal_message_allocation();
    wildcard.recipient = Some(recipient);
    wildcard.budget = Some(U256::one());
    let mut exact = wildcard.clone();
    exact.call_key = Some(call_key);
    exact.budget = Some(U256::zero());
    let mut nodes = vec![wildcard, exact];

    let (matched, _) = resolve_internal_allocation(
        &nodes,
        genvm_modules_interfaces::On::Finalized,
        recipient,
        call_key,
    )
    .expect("the stored exact key must shadow the funded wildcard");
    assert_eq!(matched, 1);

    nodes[0].budget = Some(U256::zero());
    assert_eq!(
        resolve_internal_allocation(
            &nodes,
            genvm_modules_interfaces::On::Finalized,
            recipient,
            call_key,
        )
        .expect("exact key still exists at zero remaining budget")
        .0,
        1
    );
}

#[test]
fn internal_zero_remaining_exact_phase_blocks_wildcard() {
    let recipient = calldata::Address::from([7; 20]);
    let call_key = genvm_modules_interfaces::abi_stub::CallKey([8; 32]);
    let mut wildcard = internal_message_allocation();
    wildcard.recipient = Some(recipient);
    let mut exact = wildcard.clone();
    exact.call_key = Some(call_key);
    exact.on = genvm_modules_interfaces::On::Decided;
    exact.budget = Some(U256::zero());
    let nodes = vec![wildcard, exact];

    assert!(resolve_internal_allocation(
        &nodes,
        genvm_modules_interfaces::On::Finalized,
        recipient,
        call_key,
    )
    .is_none());
}

#[test]
fn internal_allocation_keeps_zero_budget_synthetic_wildcard() {
    let recipient = calldata::Address::from([7; 20]);
    let call_key = genvm_modules_interfaces::abi_stub::CallKey([8; 32]);
    let mut synthetic = internal_message_allocation();
    synthetic.budget = Some(U256::zero());

    assert!(resolve_internal_allocation(
        &[synthetic],
        genvm_modules_interfaces::On::Finalized,
        recipient,
        call_key,
    )
    .is_some());
}

#[test]
fn internal_zero_budget_recipient_wildcard_shadows_synthetic_wildcard() {
    let recipient = calldata::Address::from([7; 20]);
    let call_key = genvm_modules_interfaces::abi_stub::CallKey([8; 32]);
    let synthetic = internal_message_allocation();
    let mut wildcard = synthetic.clone();
    wildcard.recipient = Some(recipient);
    wildcard.budget = Some(U256::zero());
    let nodes = vec![synthetic, wildcard];

    let (matched, _) = resolve_internal_allocation(
        &nodes,
        genvm_modules_interfaces::On::Finalized,
        recipient,
        call_key,
    )
    .expect("the stored recipient wildcard must shadow the synthetic one");
    assert_eq!(matched, 1);
}

#[test]
fn internal_allocation_keeps_uncapped_exact_key() {
    let recipient = calldata::Address::from([7; 20]);
    let call_key = genvm_modules_interfaces::abi_stub::CallKey([8; 32]);
    let wildcard = internal_message_allocation();
    let mut exact = wildcard.clone();
    exact.recipient = Some(recipient);
    exact.call_key = Some(call_key);
    exact.budget = None;
    let nodes = vec![wildcard, exact];
    assert_eq!(
        resolve_internal_allocation(
            &nodes,
            genvm_modules_interfaces::On::Finalized,
            recipient,
            call_key
        )
        .unwrap()
        .0,
        1
    );
}

#[test]
fn internal_allocation_does_not_search_duplicate_chain_keys_by_phase() {
    let recipient = calldata::Address::from([7; 20]);
    let call_key = genvm_modules_interfaces::abi_stub::CallKey([8; 32]);
    let mut first = internal_message_allocation();
    first.recipient = Some(recipient);
    first.call_key = Some(call_key);
    let mut duplicate = first.clone();
    duplicate.on = genvm_modules_interfaces::On::Decided;
    assert!(resolve_internal_allocation(
        &[first, duplicate],
        genvm_modules_interfaces::On::Decided,
        recipient,
        call_key
    )
    .is_none());
}

#[test]
fn internal_allocation_phase_is_checked_after_key_resolution() {
    let recipient = calldata::Address::from([7; 20]);
    let call_key = genvm_modules_interfaces::abi_stub::CallKey([8; 32]);
    let mut wildcard = internal_message_allocation();
    wildcard.recipient = Some(recipient);
    let mut exact = wildcard.clone();
    exact.call_key = Some(call_key);
    exact.on = genvm_modules_interfaces::On::Decided;
    let nodes = vec![wildcard, exact];

    assert!(resolve_internal_allocation(
        &nodes,
        genvm_modules_interfaces::On::Finalized,
        recipient,
        call_key,
    )
    .is_none());
}

#[test]
fn internal_allocation_selects_phase_within_equal_keys() {
    let recipient = calldata::Address::from([7; 20]);
    let call_key = genvm_modules_interfaces::abi_stub::CallKey([8; 32]);
    let mut finalized = internal_message_allocation();
    finalized.budget = Some(U256::one());
    let mut decided = finalized.clone();
    decided.on = genvm_modules_interfaces::On::Decided;
    decided.budget = Some(U256::from(2));
    let nodes = vec![finalized, decided];

    let (matched, _) = resolve_internal_allocation(
        &nodes,
        genvm_modules_interfaces::On::Decided,
        recipient,
        call_key,
    )
    .expect("decided allocation should match");

    assert_eq!(nodes[matched].budget, Some(U256::from(2)));
}

#[test]
fn external_allocation_candidates_follow_consensus_precedence() {
    let recipient = calldata::Address::from([7; 20]);
    let call_key = genvm_modules_interfaces::abi_stub::CallKey([8; 32]);
    let mut global_wildcard = external_message_allocation();
    global_wildcard.budget = Some(U256::one());
    let mut recipient_wildcard = global_wildcard.clone();
    recipient_wildcard.recipient = Some(recipient);
    recipient_wildcard.budget = Some(U256::from(2));
    let mut exact = recipient_wildcard.clone();
    exact.call_key = Some(call_key);
    exact.budget = Some(U256::from(3));
    let nodes = vec![global_wildcard, recipient_wildcard, exact];

    let candidates = external_allocation_candidates(&nodes, recipient, call_key);
    let budgets = candidates
        .into_iter()
        .map(|index| nodes[index].budget)
        .collect::<Vec<_>>();

    assert_eq!(
        budgets,
        vec![Some(U256::from(3)), Some(U256::from(2)), Some(U256::one())]
    );
}

#[test]
fn external_allocation_candidates_skip_zero_budget_chain_keys() {
    let recipient = calldata::Address::from([7; 20]);
    let call_key = genvm_modules_interfaces::abi_stub::CallKey([8; 32]);
    let mut synthetic = external_message_allocation();
    synthetic.budget = Some(U256::zero());
    let mut wildcard = external_message_allocation();
    wildcard.recipient = Some(recipient);
    wildcard.budget = Some(U256::one());
    let mut exact = wildcard.clone();
    exact.call_key = Some(call_key);
    exact.budget = Some(U256::zero());
    let mut nodes = vec![synthetic, wildcard, exact];

    assert_eq!(
        external_allocation_candidates(&nodes, recipient, call_key),
        vec![1, 0]
    );

    nodes[1].budget = Some(U256::zero());
    assert_eq!(
        external_allocation_candidates(&nodes, recipient, call_key),
        vec![0]
    );
}

struct TestDir(std::path::PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

        loop {
            let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let root = std::env::temp_dir()
                .join(format!("genvm-emission-test-{}-{id}", std::process::id()));
            match std::fs::create_dir(&root) {
                Ok(()) => return Self(root),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("creating emission test directory: {error}"),
            }
        }
    }
}

impl std::ops::Deref for TestDir {
    type Target = std::path::Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy, Debug)]
enum MessageEmission {
    External,
    InternalAllocation,
    InternalBalance,
    DeployAllocation,
    DeployBalance,
}

impl MessageEmission {
    const ALL: [Self; 5] = [
        Self::External,
        Self::InternalAllocation,
        Self::InternalBalance,
        Self::DeployAllocation,
        Self::DeployBalance,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::External => "external message",
            Self::InternalAllocation => "allocation-funded internal message",
            Self::InternalBalance => "balance-funded internal message",
            Self::DeployAllocation => "allocation-funded deploy message",
            Self::DeployBalance => "balance-funded deploy message",
        }
    }

    fn fee_error(self) -> &'static str {
        match self {
            Self::External => "out_of message_fee total # external",
            Self::InternalAllocation | Self::DeployAllocation => {
                "out_of message_fee total # internal"
            }
            Self::InternalBalance | Self::DeployBalance => "out_of receipt message # internal",
        }
    }
}

pub(crate) struct EmissionTestContext {
    _host_peer: std::os::unix::net::UnixStream,
    vfs: vfs::VFS,
    preview1: super::super::preview1::Context,
    pub(crate) context: Context,
    _root: TestDir,
}

impl EmissionTestContext {
    pub(crate) fn new(memory_limit: u32, fee_total: u64) -> Self {
        Self::with_fees(memory_limit, fee_total, emission_fees())
    }

    fn with_fees(memory_limit: u32, fee_total: u64, fees: crate::config::FeesConfig) -> Self {
        Self::with_fees_and_balance(memory_limit, fee_total, fees, U256::MAX)
    }

    fn with_balance(memory_limit: u32, fee_total: u64, balance: U256) -> Self {
        Self::with_fees_and_balance(memory_limit, fee_total, emission_fees(), balance)
    }

    fn with_fees_and_balance(
        memory_limit: u32,
        fee_total: u64,
        fees: crate::config::FeesConfig,
        balance: U256,
    ) -> Self {
        Self::build(
            memory_limit,
            fee_total,
            fees,
            balance,
            "{}",
            crate::runners::cache::Forks::new(),
        )
    }

    pub(crate) fn with_registry(registry: &str, forks: &str) -> Self {
        Self::build(
            u32::MAX,
            100,
            emission_fees(),
            U256::MAX,
            registry,
            crate::runners::cache::parse_forks(forks, ',').unwrap(),
        )
    }

    /// Installs each `(name, hash byte, runner.json)` as a runner of an active fork
    pub(crate) fn with_runners(
        debug_mode: genvm_common::DebugMode,
        runners: &[(&str, u8, &str)],
    ) -> Self {
        let registry = runners
            .iter()
            .map(|(name, byte, _)| {
                let hash = runner_hash(*byte);
                format!(
                    r#""{name}": {{"latest": "{hash}", "versions": {{"{hash}": {{"forks": "{LINE_FORK}"}}}}}}"#
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let test = Self::build_with_mode(
            u32::MAX,
            100,
            emission_fees(),
            U256::MAX,
            &format!("{{{registry}}}"),
            crate::runners::cache::parse_forks(LINE_FORK, ',').unwrap(),
            (rt::RunMode::Leader, None),
            debug_mode,
        );
        for (name, byte, runner_json) in runners {
            let path = runner_archive_path(&test._root, name, &runner_hash(*byte));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                runner_zip(&[("runner.json", runner_json.as_bytes())]),
            )
            .unwrap();
        }
        test
    }

    /// Spawns a VM over `context.data`; the guard keeps its host and runners alive
    pub(crate) async fn spawn_vm(self) -> (rt::vm::UnboundVM, impl Sized) {
        let supervisor = self.context.data.supervisor.clone();
        let vm = rt::supervisor::spawn(&supervisor, Box::new(self.context.data))
            .await
            .ok()
            .expect("spawning a test VM");
        (vm, (self._host_peer, self._root))
    }

    fn build(
        memory_limit: u32,
        fee_total: u64,
        fees: crate::config::FeesConfig,
        balance: U256,
        registry: &str,
        forks: crate::runners::cache::Forks,
    ) -> Self {
        Self::build_with_mode(
            memory_limit,
            fee_total,
            fees,
            balance,
            registry,
            forks,
            (rt::RunMode::Leader, None),
            genvm_common::DebugMode::Disabled,
        )
    }

    pub(super) fn with_nondet_mode(run_mode: rt::RunMode, proposal: bytes::Bytes) -> Self {
        Self::build_with_mode(
            u32::MAX,
            100,
            emission_fees(),
            U256::MAX,
            "{}",
            Default::default(),
            (run_mode, Some(vec![proposal])),
            genvm_common::DebugMode::Disabled,
        )
    }

    fn build_with_mode(
        memory_limit: u32,
        fee_total: u64,
        fees: crate::config::FeesConfig,
        balance: U256,
        registry: &str,
        forks: crate::runners::cache::Forks,
        (run_mode, leader_nondet_results): (rt::RunMode, Option<Vec<bytes::Bytes>>),
        debug_mode: genvm_common::DebugMode,
    ) -> Self {
        let root = TestDir::new();
        let runners_dir = root.join("runners");
        let registry_dir = root.join("registry");
        std::fs::create_dir_all(&runners_dir).unwrap();
        std::fs::create_dir_all(&registry_dir).unwrap();
        std::fs::write(registry_dir.join("all.json"), registry).unwrap();

        let shared_data = sync::DArc::new(rt::SharedData {
            allow_two_workers: true,
            run_mode,
            genvm_id: genvm_modules_interfaces::GenVMId(0),
            debug_mode,
            metrics: crate::Metrics {
                hosts: vec![Default::default()].into_boxed_slice(),
                ..Default::default()
            },
            data_fees_limit: rt::fees::DataLimit::new(
                std::iter::once("test")
                    .chain(
                        fees.message_receipt
                            .buckets
                            .iter()
                            .map(|name| name.as_str()),
                    )
                    .map(|name| (name.to_owned(), U256::from(fee_total)))
                    .collect(),
                fees.clone(),
                Default::default(),
            )
            .unwrap(),
            det_fuel_budget: rt::DetFuelBudget::new(None),
            llm_consumption: tokio::sync::Mutex::new(U256::zero()),
        });
        let host_data = genvm_modules_interfaces::HostData {
            node_address: String::new(),
            tx_id: String::new(),
            rest: Default::default(),
        };
        let module = |name: &str, metrics| {
            Arc::new(crate::modules::Module::new(
                crate::modules::ModuleNamedArgs {
                    name: name.to_owned(),
                    url: "127.0.0.1:1".to_owned(),
                    gas_data: Default::default(),
                    initial_time_units_allocation: 0,
                },
                genvm_modules_interfaces::GenVMId(0),
                genvm_modules_interfaces::Role::Leader,
                host_data.clone(),
                metrics,
            ))
        };
        let modules = crate::modules::All {
            web: module("web", shared_data.gep(|data| &data.metrics.web_module)),
            llm: module("llm", shared_data.gep(|data| &data.metrics.llm_module)),
        };
        let (host_stream, host_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let host = host::Host::new(
            Box::new(genvm_common::util::buf_stream::BufStream::new(host_stream)),
            shared_data.gep(|data| &data.metrics.hosts[0]),
        );
        let config = crate::config::Config {
            modules: crate::config::Modules {
                llm: crate::config::Module {
                    address: "127.0.0.1:1".to_owned(),
                },
                web: crate::config::Module {
                    address: "127.0.0.1:1".to_owned(),
                },
            },
            fees,
            cache_dir: root.join("cache").to_string_lossy().into_owned(),
            runners_dir: runners_dir.to_string_lossy().into_owned(),
            registry_dir: registry_dir.to_string_lossy().into_owned(),
            base: genvm_common::BaseConfig {
                threads: 1,
                blocking_threads: 1,
                log_level: genvm_common::logger::Level::Info,
                log_disable: String::new(),
            },
        };
        let supervisor = rt::supervisor::Supervisor::start(
            &config,
            rt::supervisor::Ctor {
                shared_data: shared_data.clone(),
                modules,
                locked_slots: host::LockedSlotsSet::empty(),
                leader_nondet_results,
                emit_leader_public_data: false,
                multi_host: host::MultiHost::new(vec![host], Vec::new()),
                record_actions: Vec::new(),
                forks,
                force_backend: None,
            },
        )
        .unwrap();
        supervisor
            .balances
            .insert(calldata::Address::zero(), balance);

        let limiter = rt::memlimiter::Limiter::with_limit(memory_limit);
        let permissions = base::Permissions {
            deterministic: true,
            write_storage: true,
            send_messages: true,
            call_others: false,
            spawn_nondet: false,
            can_use_balance_for_message_fees: true,
        };
        let conf = base::Config {
            needs_error_fingerprint: false,
            permissions,
            execution: base::Execution {
                state_mode: public_abi::StorageView::Default,
                topmost_runner_id: crate::runners::Id::Custom {
                    hash: Bytes32Hash::ZERO,
                },
            },
        };
        let address = calldata::Address::zero();
        let storage = rt::vm::storage::Storage::new(
            address,
            supervisor.get_storage_limiter(),
            limiter.clone(),
            StorageHostHolder(
                supervisor.host.clone(),
                ReadToken {
                    mode: public_abi::StorageView::Default,
                    account: address,
                },
            ),
        );
        let message_data = ExtendedMessage {
            message: abi::entry::MessageData {
                contract_address: address,
                sender_address: address,
                origin_address: address,
                signer_address: address,
                stack: Vec::new(),
                chain_id: num_bigint::BigInt::from(0),
                value: num_bigint::BigInt::from(0),
                is_init: false,
                datetime: jiff::Timestamp::UNIX_EPOCH,
                create2: abi::entry::Create2Data {
                    deployer: address,
                    code_hash: [0; 32],
                },
            },
            entry_kind: public_abi::EntryKind::Main,
            entry_data: bytes::Bytes::new(),
            entry_stage_data: calldata::Value::Null,
        };
        let context = Context {
            data: SingleVMData {
                conf: conf.clone(),
                limiter: limiter.clone(),
                remaining_recursion: top_limits::VM_RECURSION,
                spawn_kind: "test".to_owned(),
                message_data,
                supervisor: supervisor.clone(),
                storage,
                accumulator: VMDataAccumulator {
                    data_fees_limit: shared_data.gep(|data| &data.data_fees_limit),
                    messages_value_decremented: U256::zero(),
                    emissions: Vec::new(),
                    message_fee_allocation: vec![
                        external_message_allocation(),
                        internal_message_allocation(),
                    ],
                    message_fee_allocation_consumed: vec![U256::zero(); 2],
                },
                det_subvm_hashes: Default::default(),
                granted_custom: Vec::new(),
                web_sockets: Default::default(),
            },
            loaded: Default::default(),
            limiter: limiter.clone(),
            gl_call_forbidden: false,
            start_time: std::time::Instant::now(),
            prev_time: std::time::Instant::now(),
        };

        Self {
            _host_peer: host_peer,
            vfs: vfs::VFS::new(Vec::new(), limiter).unwrap(),
            preview1: super::super::preview1::Context::new(
                jiff::Timestamp::UNIX_EPOCH,
                conf,
                [0; 32],
            ),
            context,
            _root: root,
        }
    }

    pub(super) fn wasi(&mut self) -> ContextVFS<'_> {
        ContextVFS {
            vfs: &mut self.vfs,
            preview1: &mut self.preview1,
            context: &mut self.context,
        }
    }

    async fn emit_message(
        &mut self,
        emission: MessageEmission,
    ) -> Result<generated::types::Fd, generated::types::Error> {
        let mut wasi = self.wasi();
        match emission {
            MessageEmission::External => {
                wasi.gl_call_emit_external_message(
                    calldata::Address::zero(),
                    bytes::Bytes::new(),
                    U256::zero(),
                )
                .await
            }
            MessageEmission::InternalAllocation | MessageEmission::InternalBalance => {
                let use_balance = matches!(emission, MessageEmission::InternalBalance);
                wasi.gl_call_emit_internal_message(
                    grant_address(1),
                    abi::entry::MainCallData {
                        name: None,
                        args: None,
                        kwargs: None,
                    },
                    EmitInternalMessageArgs {
                        value: U256::zero(),
                        on: gl_call::On::Finalized,
                        use_balance,
                        fee_params: use_balance.then(valid_params),
                        descendants: None,
                    },
                )
                .await
            }
            MessageEmission::DeployAllocation | MessageEmission::DeployBalance => {
                let use_balance = matches!(emission, MessageEmission::DeployBalance);
                wasi.gl_call_emit_internal_deploy_message(
                    abi::entry::MainDeployData {
                        args: None,
                        kwargs: None,
                    },
                    gl_call::On::Finalized,
                    use_balance.then(valid_params),
                    super::message::EmitInternalDeployMessageArgs {
                        code: bytes::Bytes::new(),
                        value: U256::zero(),
                        salt_nonce: U256::zero(),
                        use_balance,
                        descendants: None,
                    },
                )
                .await
            }
        }
    }

    pub(crate) async fn shutdown(self) {
        rt::supervisor::await_nondet_vms(&self.context.data.supervisor)
            .await
            .unwrap();
    }
}

fn trap_message(error: generated::types::Error) -> String {
    let trap: wasmtime::Error = error.downcast().expect_err("expected a trap");
    trap.to_string()
}

#[tokio::test]
async fn external_calldata_warns_only_for_incomplete_selector() {
    struct LogWriter {
        thread: std::thread::ThreadId,
        bytes: Arc<std::sync::Mutex<Vec<u8>>>,
    }

    impl std::io::Write for LogWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if std::thread::current().id() == self.thread {
                self.bytes.lock().unwrap().extend_from_slice(bytes);
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let logs = Arc::new(std::sync::Mutex::new(Vec::new()));
    genvm_common::logger::initialize(
        genvm_common::logger::Level::Warn,
        "",
        LogWriter {
            thread: std::thread::current().id(),
            bytes: logs.clone(),
        },
    );
    for len in 0..=5 {
        let mut test = EmissionTestContext::new(u32::MAX, 100);
        logs.lock().unwrap().clear();
        test.wasi()
            .gl_call_emit_external_message(
                calldata::Address::zero(),
                bytes::Bytes::from(vec![0x12; len]),
                U256::zero(),
            )
            .await
            .unwrap();
        let captured = std::mem::take(&mut *logs.lock().unwrap());
        let warnings = serde_json::Deserializer::from_slice(&captured)
            .into_iter::<serde_json::Value>()
            .map(Result::unwrap)
            .filter(|record| {
                record["message"]
                    == "calldata too short for method selector, using unnamed call key"
            })
            .collect::<Vec<_>>();
        assert_eq!(
            warnings.len(),
            usize::from((1..4).contains(&len)),
            "len={len}"
        );
        for warning in warnings {
            assert_eq!(warning["level"], "warn");
            assert_eq!(warning["audience"], "user");
            assert_eq!(warning["len"], len.to_string());
        }
        test.shutdown().await;
    }
}

#[tokio::test]
async fn internal_zero_remaining_exact_fails_before_using_wildcard() {
    for emission in [
        MessageEmission::InternalAllocation,
        MessageEmission::DeployAllocation,
    ] {
        let mut test = EmissionTestContext::new(u32::MAX, 100);
        let mut wildcard = internal_message_allocation();
        wildcard.recipient = Some(match emission {
            MessageEmission::InternalAllocation => grant_address(1),
            _ => calldata::Address::zero(),
        });
        wildcard.subtree = bytes::Bytes::from_static(b"wildcard subtree");
        let mut exact = wildcard.clone();
        exact.call_key = Some(genvm_modules_interfaces::CallKey(match emission {
            MessageEmission::InternalAllocation => abi::CallKey::UNNAMED.0,
            _ => abi::CallKey::DEPLOY.0,
        }));
        exact.budget = Some(U256::zero());
        exact.subtree = bytes::Bytes::from_static(b"exact subtree");
        let accumulator = &mut test.context.data.accumulator;
        accumulator.message_fee_allocation = vec![exact, wildcard];
        accumulator.message_fee_allocation_consumed = vec![U256::zero(); 2];

        let error = trap_message(test.emit_message(emission).await.unwrap_err());
        assert!(
            error.contains("out_of message_fee allocation_budget # internal"),
            "{error}"
        );
        let accumulator = &test.context.data.accumulator;
        assert_eq!(accumulator.message_fee_allocation_consumed[0], U256::zero());
        assert_eq!(accumulator.message_fee_allocation_consumed[1], U256::zero());
        assert!(accumulator.emissions.is_empty());

        // The wildcard can fund this emission only when no exact key exists.
        let accumulator = &mut test.context.data.accumulator;
        accumulator.message_fee_allocation.remove(0);
        accumulator.message_fee_allocation_consumed.remove(0);
        test.emit_message(emission).await.unwrap();
        let accumulator = &test.context.data.accumulator;
        assert!(!accumulator.message_fee_allocation_consumed[0].is_zero());
        match &accumulator.emissions[0] {
            domain::ExecutionEmission::InternalMessage { subtree, .. }
            | domain::ExecutionEmission::InternalDeployMessage { subtree, .. } => {
                assert_eq!(subtree.as_ref(), b"wildcard subtree")
            }
            other => panic!("unexpected emission: {other:?}"),
        }

        test.shutdown().await;
    }
}

#[tokio::test]
async fn internal_local_exhaustion_never_spills_to_wildcard() {
    for emission in [
        MessageEmission::InternalAllocation,
        MessageEmission::DeployAllocation,
    ] {
        let mut test = EmissionTestContext::new(u32::MAX, 100);
        let mut exact = internal_message_allocation();
        exact.recipient = Some(match emission {
            MessageEmission::InternalAllocation => grant_address(1),
            _ => calldata::Address::zero(),
        });
        exact.call_key = Some(genvm_modules_interfaces::CallKey(match emission {
            MessageEmission::InternalAllocation => abi::CallKey::UNNAMED.0,
            _ => abi::CallKey::DEPLOY.0,
        }));
        exact.budget = Some(U256::one());
        test.context
            .data
            .accumulator
            .message_fee_allocation
            .push(exact);
        test.context
            .data
            .accumulator
            .message_fee_allocation_consumed
            .push(U256::zero());
        test.emit_message(emission).await.unwrap();
        let count = test.context.data.accumulator.emissions.len();
        let error = trap_message(test.emit_message(emission).await.unwrap_err());
        assert!(
            error.contains("out_of message_fee allocation_budget # internal"),
            "{error}"
        );
        assert_eq!(test.context.data.accumulator.emissions.len(), count);
        assert_eq!(
            test.context
                .data
                .accumulator
                .message_fee_allocation_consumed[1],
            U256::zero()
        );
        test.shutdown().await;
    }
}

#[tokio::test]
async fn uncapped_allocation_still_obeys_pool_budget() {
    let mut test = EmissionTestContext::new(u32::MAX, 2);
    test.context.data.accumulator.message_fee_allocation[1].budget = None;
    test.emit_message(MessageEmission::InternalAllocation)
        .await
        .unwrap();
    let error = trap_message(
        test.emit_message(MessageEmission::InternalAllocation)
            .await
            .unwrap_err(),
    );
    assert!(
        error.contains("out_of message_fee total # internal"),
        "{error}"
    );
    assert_eq!(test.context.data.accumulator.emissions.len(), 1);
    test.shutdown().await;
}

#[tokio::test]
async fn external_exhaustion_spills_but_absence_is_unallocated() {
    let mut test = EmissionTestContext::new(u32::MAX, 100);
    let mut exact = external_message_allocation();
    exact.recipient = Some(calldata::Address::zero());
    exact.call_key = Some(genvm_modules_interfaces::CallKey([0; 32]));
    exact.budget = Some(U256::one());
    test.context
        .data
        .accumulator
        .message_fee_allocation
        .push(exact);
    test.context
        .data
        .accumulator
        .message_fee_allocation_consumed
        .push(U256::zero());
    test.emit_message(MessageEmission::External).await.unwrap();
    test.emit_message(MessageEmission::External).await.unwrap();
    assert_eq!(
        test.context
            .data
            .accumulator
            .message_fee_allocation_consumed[0],
        U256::one()
    );
    assert_eq!(
        test.context
            .data
            .accumulator
            .message_fee_allocation_consumed[2],
        U256::one()
    );
    test.context.data.accumulator.message_fee_allocation[0].budget = Some(U256::one());
    let error = trap_message(
        test.emit_message(MessageEmission::External)
            .await
            .unwrap_err(),
    );
    assert!(
        error.contains("out_of message_fee allocation_budget # external"),
        "{error}"
    );
    test.context.data.accumulator.message_fee_allocation.clear();
    test.context
        .data
        .accumulator
        .message_fee_allocation_consumed
        .clear();
    test.emit_message(MessageEmission::External).await.unwrap();
    assert_eq!(test.context.data.accumulator.emissions.len(), 3);
    test.shutdown().await;
}

#[tokio::test]
async fn external_zero_budget_chain_keys_are_unallocated() {
    let mut test = EmissionTestContext::new(u32::MAX, 100);
    let mut wildcard = external_message_allocation();
    wildcard.recipient = Some(calldata::Address::zero());
    wildcard.budget = Some(U256::zero());
    let mut exact = wildcard.clone();
    exact.call_key = Some(genvm_modules_interfaces::CallKey([0; 32]));
    let accumulator = &mut test.context.data.accumulator;
    accumulator.message_fee_allocation = vec![exact, wildcard];
    accumulator.message_fee_allocation_consumed = vec![U256::zero(); 2];

    test.emit_message(MessageEmission::External).await.unwrap();
    assert_eq!(
        test.context
            .data
            .accumulator
            .message_fee_allocation_consumed,
        vec![U256::zero(); 2]
    );

    let accumulator = &mut test.context.data.accumulator;
    accumulator.message_fee_allocation[1].budget = Some(U256::one());
    accumulator.message_fee_allocation_consumed[1] = U256::one();
    let error = trap_message(
        test.emit_message(MessageEmission::External)
            .await
            .unwrap_err(),
    );
    assert!(
        error.contains("out_of message_fee allocation_budget # external"),
        "{error}"
    );
    test.shutdown().await;
}

#[test]
fn emission_allocation_includes_fixed_and_payload_costs() {
    assert_eq!(
        emission_allocation_size(&[3, 5]),
        u64::from(memory_limiter_consts::EXECUTION_EMISSION_BASE_SIZE) + 8
    );
}

#[test]
fn emission_allocation_overflow_cannot_fit_the_budget() {
    assert_eq!(emission_allocation_size(&[u64::MAX]), u64::MAX);
}

#[test]
fn first_message_flag_ignores_events_and_flips_after_a_message() {
    let event = domain::ExecutionEmission::Event {
        topics: Vec::new(),
        blob: calldata::Map::new().into(),
        storage_fee: U256::zero(),
    };
    assert!(next_message_is_first(&[event]));

    let message = domain::ExecutionEmission::ExternalMessage {
        address: calldata::Address::zero(),
        calldata: bytes::Bytes::new(),
        value: U256::zero(),
        message_fee: U256::zero(),
        receipt_fee: U256::zero(),
        fee_params: abi::fees::ExternalMessageParams {
            gas_limit: U256::zero(),
            max_gas_price: U256::zero(),
        },
    };
    assert!(!next_message_is_first(&[message]));
}

#[tokio::test]
async fn messages_rejected_by_memory_are_not_appended_or_charged() {
    for emission in MessageEmission::ALL {
        let mut test = EmissionTestContext::new(0, 1);

        let error = test.emit_message(emission).await.unwrap_err();

        let message = trap_message(error);
        assert!(
            message.contains("out_of memory"),
            "unexpected error for {}: {message}",
            emission.name()
        );
        assert!(
            test.context.data.accumulator.emissions.is_empty(),
            "{} was appended",
            emission.name()
        );
        assert_eq!(
            test.context
                .data
                .supervisor
                .shared_data
                .data_fees_limit
                .remaining()
                .await,
            std::collections::BTreeMap::from([("test".to_owned(), U256::from(1))]),
            "{} was charged",
            emission.name()
        );
        assert!(
            test.context
                .data
                .accumulator
                .message_fee_allocation
                .iter()
                .all(|node| node.budget == Some(U256::from(100))),
            "{} consumed its allocation budget",
            emission.name()
        );

        test.shutdown().await;
    }
}

#[tokio::test]
async fn messages_rejected_by_fee_are_not_appended_and_release_memory() {
    for emission in MessageEmission::ALL {
        let mut test = EmissionTestContext::new(u32::MAX, 0);
        let memory_before = test.context.limiter.get_remaining_memory();

        let error = test.emit_message(emission).await.unwrap_err();

        let message = trap_message(error);
        assert!(
            message.contains(emission.fee_error()),
            "unexpected error for {}: {message}",
            emission.name()
        );
        assert!(
            test.context.data.accumulator.emissions.is_empty(),
            "{} was appended",
            emission.name()
        );
        assert_eq!(
            test.context.limiter.get_remaining_memory(),
            memory_before,
            "{} retained memory",
            emission.name()
        );
        assert_eq!(
            test.context.limiter.get_new_permanent_allocations(),
            0,
            "{} committed memory",
            emission.name()
        );
        assert!(
            test.context
                .data
                .accumulator
                .message_fee_allocation
                .iter()
                .all(|node| node.budget == Some(U256::from(100))),
            "{} consumed its allocation budget",
            emission.name()
        );
        let consumed = test
            .context
            .data
            .supervisor
            .shared_data
            .data_fees_limit
            .consumed()
            .await;
        assert_eq!(
            consumed.message_fee,
            U256::zero(),
            "{} consumed a message fee",
            emission.name()
        );
        assert_eq!(
            consumed.message_receipt,
            U256::zero(),
            "{} consumed a receipt fee",
            emission.name()
        );
        assert_eq!(
            test.context.data.accumulator.messages_value_decremented,
            U256::zero(),
            "{} consumed balance",
            emission.name()
        );

        test.shutdown().await;
    }
}

#[tokio::test]
async fn unallocated_external_receipt_exhaustion_is_classified_as_receipt() {
    let mut test = EmissionTestContext::new(u32::MAX, 0);
    test.context
        .data
        .accumulator
        .message_fee_allocation
        .retain(|node| {
            matches!(
                &node.fee_params,
                genvm_modules_interfaces::fees::MessageAllocationNodeParams::Internal(_)
            )
        });

    let error = test
        .emit_message(MessageEmission::External)
        .await
        .unwrap_err();

    assert!(trap_message(error).contains("out_of receipt message"));
    test.shutdown().await;
}

#[tokio::test]
async fn repeated_internal_messages_preserve_opaque_subtree_and_charge_budgets() {
    for emission in [
        MessageEmission::InternalAllocation,
        MessageEmission::DeployAllocation,
    ] {
        let mut test = EmissionTestContext::new(u32::MAX, 14);
        let subtree = bytes::Bytes::from_static(b"opaque subtree and proof");
        test.context.data.accumulator.message_fee_allocation[1].children_budget = U256::from(5);
        test.context.data.accumulator.message_fee_allocation[1].subtree = subtree.clone();

        test.emit_message(emission).await.unwrap();
        test.emit_message(emission).await.unwrap();

        let emission_data = |emission: &domain::ExecutionEmission| match emission {
            domain::ExecutionEmission::InternalMessage {
                message_fee,
                subtree,
                ..
            }
            | domain::ExecutionEmission::InternalDeployMessage {
                message_fee,
                subtree,
                ..
            } => (*message_fee, subtree.clone()),
            other => panic!("unexpected emission: {other:?}"),
        };
        let first = emission_data(&test.context.data.accumulator.emissions[0]);
        let second = emission_data(&test.context.data.accumulator.emissions[1]);
        assert_eq!(first.0, U256::from(6), "{}", emission.name());
        assert_eq!(second.0, U256::from(6), "{}", emission.name());
        assert_eq!(first.1, second.1, "{} subtree changed", emission.name());
        assert_eq!(first.1, subtree, "{} subtree rewritten", emission.name());
        assert_eq!(
            test.context.data.accumulator.message_fee_allocation[1].budget,
            Some(U256::from(100)),
            "{}",
            emission.name()
        );
        assert_eq!(
            test.context
                .data
                .accumulator
                .message_fee_allocation_consumed[1],
            U256::from(12),
            "{}",
            emission.name()
        );
        let consumed = test
            .context
            .data
            .supervisor
            .shared_data
            .data_fees_limit
            .consumed()
            .await;
        assert_eq!(consumed.message_fee, U256::from(12), "{}", emission.name());
        assert_eq!(
            consumed.message_receipt,
            U256::from(2),
            "{}",
            emission.name()
        );

        test.shutdown().await;
    }
}

#[tokio::test]
async fn allocation_zero_price_caps_reject_calls_and_deploys_without_charging() {
    for emission in [
        MessageEmission::InternalAllocation,
        MessageEmission::DeployAllocation,
    ] {
        for cap in 0..3 {
            let mut test = EmissionTestContext::new(u32::MAX, 100);
            let mut exact = internal_message_allocation();
            exact.recipient = Some(match emission {
                MessageEmission::InternalAllocation => grant_address(1),
                _ => calldata::Address::zero(),
            });
            let genvm_modules_interfaces::fees::MessageAllocationNodeParams::Internal(params) =
                &mut exact.fee_params
            else {
                unreachable!()
            };
            let params = Arc::make_mut(params);
            match cap {
                0 => params.max_price_gen_per_time_unit = U256::zero(),
                1 => params.storage_fee_max_gas_price = U256::zero(),
                _ => params.receipt_fee_max_gas_price = U256::zero(),
            }
            test.context
                .data
                .accumulator
                .message_fee_allocation
                .push(exact);
            test.context
                .data
                .accumulator
                .message_fee_allocation_consumed
                .push(U256::zero());
            let memory_before = test.context.limiter.get_remaining_memory();

            let error = test.emit_message(emission).await.unwrap_err();

            assert_eq!(
                errno(error),
                generated::types::Errno::Inval,
                "{} cap {cap}",
                emission.name()
            );
            assert!(
                test.context.data.accumulator.emissions.is_empty(),
                "{} emitted",
                emission.name()
            );
            assert_eq!(test.context.limiter.get_remaining_memory(), memory_before);
            assert_eq!(
                test.context
                    .data
                    .accumulator
                    .message_fee_allocation_consumed,
                vec![U256::zero(); 3]
            );
            let consumed = test
                .context
                .data
                .supervisor
                .shared_data
                .data_fees_limit
                .consumed()
                .await;
            assert_eq!(consumed.message_fee, U256::zero());
            assert_eq!(consumed.message_receipt, U256::zero());
            test.shutdown().await;
        }
    }
}

#[tokio::test]
async fn opaque_subtree_length_is_charged_before_emission() {
    for emission in [
        MessageEmission::InternalAllocation,
        MessageEmission::DeployAllocation,
    ] {
        for length in [0, 1, 31, 32, 33, 512] {
            for remaining in [length, length + 1] {
                let mut fees = emission_fees();
                fees.message_receipt.delta_expr = "\\attrs = attrs.subtreeLength".to_owned();
                let mut test = EmissionTestContext::with_fees(u32::MAX, remaining, fees);
                let subtree = bytes::Bytes::from(vec![0xab; length as usize]);
                test.context.data.accumulator.message_fee_allocation[1].subtree = subtree.clone();
                let result = test.emit_message(emission).await;
                if remaining == length {
                    let error = trap_message(result.unwrap_err());
                    assert!(
                        error.contains("out_of message_fee total # internal"),
                        "{error}"
                    );
                    assert!(test.context.data.accumulator.emissions.is_empty());
                    assert_eq!(
                        test.context
                            .data
                            .accumulator
                            .message_fee_allocation_consumed[1],
                        U256::zero()
                    );
                } else {
                    result.unwrap();
                    let emitted = match &test.context.data.accumulator.emissions[0] {
                        domain::ExecutionEmission::InternalMessage {
                            subtree,
                            receipt_fee,
                            ..
                        }
                        | domain::ExecutionEmission::InternalDeployMessage {
                            subtree,
                            receipt_fee,
                            ..
                        } => (subtree, receipt_fee),
                        other => panic!("unexpected emission: {other:?}"),
                    };
                    assert_eq!(emitted.0, &subtree);
                    assert_eq!(*emitted.1, U256::from(length));
                }
                test.shutdown().await;
            }
        }
    }
}

#[tokio::test]
async fn children_budget_must_fit_the_matched_allocation() {
    for emission in [
        MessageEmission::InternalAllocation,
        MessageEmission::DeployAllocation,
    ] {
        let mut test = EmissionTestContext::new(u32::MAX, 1000);
        test.context.data.accumulator.message_fee_allocation[1].children_budget = U256::from(100);
        let error = trap_message(test.emit_message(emission).await.unwrap_err());
        assert!(
            error.contains("out_of message_fee allocation_budget # internal"),
            "{error}"
        );
        assert!(test.context.data.accumulator.emissions.is_empty());
        assert_eq!(
            test.context
                .data
                .accumulator
                .message_fee_allocation_consumed[1],
            U256::zero()
        );
        test.shutdown().await;
    }
}

#[tokio::test]
async fn child_budget_fee_failure_is_atomic() {
    let mut test = EmissionTestContext::new(u32::MAX, 6);
    test.context.data.accumulator.message_fee_allocation[1].children_budget = U256::from(5);
    let memory_before = test.context.limiter.get_remaining_memory();

    let error = test
        .emit_message(MessageEmission::InternalAllocation)
        .await
        .unwrap_err();

    assert!(
        trap_message(error).contains("out_of message_fee total # internal"),
        "unexpected fee error"
    );
    assert!(test.context.data.accumulator.emissions.is_empty());
    assert_eq!(
        test.context.data.accumulator.message_fee_allocation[1].budget,
        Some(U256::from(100))
    );
    assert_eq!(
        test.context
            .data
            .accumulator
            .message_fee_allocation_consumed[1],
        U256::zero()
    );
    assert_eq!(test.context.limiter.get_remaining_memory(), memory_before);
    let consumed = test
        .context
        .data
        .supervisor
        .shared_data
        .data_fees_limit
        .consumed()
        .await;
    assert_eq!(consumed.message_fee, U256::zero());
    assert_eq!(consumed.message_receipt, U256::zero());

    test.shutdown().await;
}

#[tokio::test]
async fn child_budget_overflow_is_internal_and_has_no_effect() {
    let mut test = EmissionTestContext::new(u32::MAX, 1);
    test.context.data.accumulator.message_fee_allocation[1].children_budget = U256::MAX;
    let memory_before = test.context.limiter.get_remaining_memory();

    let error = test
        .emit_message(MessageEmission::InternalAllocation)
        .await
        .unwrap_err();

    assert!(
        trap_message(error).contains("message declared budget overflow"),
        "unexpected overflow error"
    );
    assert!(test.context.data.accumulator.emissions.is_empty());
    assert_eq!(
        test.context.data.accumulator.message_fee_allocation[1].budget,
        Some(U256::from(100))
    );
    assert_eq!(
        test.context
            .data
            .accumulator
            .message_fee_allocation_consumed[1],
        U256::zero()
    );
    assert_eq!(test.context.limiter.get_remaining_memory(), memory_before);
    let consumed = test
        .context
        .data
        .supervisor
        .shared_data
        .data_fees_limit
        .consumed()
        .await;
    assert_eq!(consumed.message_fee, U256::zero());
    assert_eq!(consumed.message_receipt, U256::zero());

    test.shutdown().await;
}

#[tokio::test]
async fn zero_internal_recipient_is_rejected_before_charging() {
    for use_balance in [false, true] {
        let mut test = EmissionTestContext::new(u32::MAX, 100);
        let memory_before = test.context.limiter.get_remaining_memory();
        let result = test
            .wasi()
            .gl_call_emit_internal_message(
                calldata::Address::zero(),
                abi::entry::MainCallData {
                    name: None,
                    args: None,
                    kwargs: None,
                },
                EmitInternalMessageArgs {
                    value: U256::one(),
                    on: gl_call::On::Finalized,
                    use_balance,
                    fee_params: use_balance.then(valid_params),
                    descendants: None,
                },
            )
            .await;
        assert!(result.is_err(), "zero recipient must be rejected");
        assert_eq!(
            result.unwrap_err().downcast().unwrap(),
            generated::types::Errno::Inval
        );
        assert_eq!(test.context.limiter.get_remaining_memory(), memory_before);
        let accumulator = &test.context.data.accumulator;
        assert!(accumulator.emissions.is_empty());
        assert_eq!(accumulator.messages_value_decremented, U256::zero());
        assert!(accumulator
            .message_fee_allocation_consumed
            .iter()
            .all(U256::is_zero));
        let consumed = test
            .context
            .data
            .supervisor
            .shared_data
            .data_fees_limit
            .consumed()
            .await;
        assert_eq!(consumed.message_fee, U256::zero());
        assert_eq!(consumed.message_receipt, U256::zero());
        test.shutdown().await;
    }
}

#[tokio::test]
async fn balance_descendant_grant_is_emitted_and_reserved_once() {
    let mut test = EmissionTestContext::new(u32::MAX, 100);

    test.wasi()
        .gl_call_emit_internal_message(
            grant_address(1),
            abi::entry::MainCallData {
                name: None,
                args: None,
                kwargs: None,
            },
            EmitInternalMessageArgs {
                value: U256::zero(),
                on: gl_call::On::Finalized,
                use_balance: true,
                fee_params: Some(valid_params()),
                descendants: Some(gl_call::Descendants::Open(U256::from(3))),
            },
        )
        .await
        .unwrap();

    let [domain::ExecutionEmission::InternalMessage {
        message_fee,
        subtree,
        use_balance,
        ..
    }] = test.context.data.accumulator.emissions.as_slice()
    else {
        panic!("expected one internal message")
    };
    assert!(*use_balance);
    assert_eq!(*message_fee, U256::from(4));
    assert_eq!(subtree.len(), 224);
    assert_eq!(
        test.context.data.accumulator.messages_value_decremented,
        U256::from(4)
    );
    assert_eq!(
        test.context
            .data
            .supervisor
            .shared_data
            .data_fees_limit
            .consumed()
            .await
            .message_fee,
        U256::zero()
    );

    test.shutdown().await;
}

#[tokio::test]
async fn balance_deploy_descendant_grant_is_emitted_and_reserved_once() {
    let mut test = EmissionTestContext::new(u32::MAX, 100);

    test.wasi()
        .gl_call_emit_internal_deploy_message(
            abi::entry::MainDeployData {
                args: None,
                kwargs: None,
            },
            gl_call::On::Finalized,
            Some(valid_params()),
            EmitInternalDeployMessageArgs {
                code: bytes::Bytes::new(),
                value: U256::zero(),
                salt_nonce: U256::zero(),
                use_balance: true,
                descendants: Some(gl_call::Descendants::Open(U256::from(3))),
            },
        )
        .await
        .unwrap();

    let [domain::ExecutionEmission::InternalDeployMessage {
        message_fee,
        subtree,
        use_balance,
        ..
    }] = test.context.data.accumulator.emissions.as_slice()
    else {
        panic!("expected one internal deploy message")
    };
    assert!(*use_balance);
    assert_eq!(*message_fee, U256::from(4));
    assert_eq!(subtree.len(), 224);
    assert_eq!(
        test.context.data.accumulator.messages_value_decremented,
        U256::from(4)
    );

    test.shutdown().await;
}

#[tokio::test]
async fn zero_declared_budget_balance_messages_are_rejected() {
    let mut fees = emission_fees();
    fees.message_fee.delta_expr = "\\attrs = 0".to_owned();
    let mut test = EmissionTestContext::with_fees(u32::MAX, 100, fees);

    let error = test
        .wasi()
        .gl_call_emit_internal_message(
            grant_address(1),
            abi::entry::MainCallData {
                name: None,
                args: None,
                kwargs: None,
            },
            EmitInternalMessageArgs {
                value: U256::zero(),
                on: gl_call::On::Finalized,
                use_balance: true,
                fee_params: Some(valid_params()),
                descendants: None,
            },
        )
        .await
        .unwrap_err();
    let message = trap_message(error);
    assert!(
        message.contains("fee below_minimum"),
        "unexpected error: {message}"
    );

    let error = test
        .wasi()
        .gl_call_emit_internal_deploy_message(
            abi::entry::MainDeployData {
                args: None,
                kwargs: None,
            },
            gl_call::On::Finalized,
            Some(valid_params()),
            EmitInternalDeployMessageArgs {
                code: bytes::Bytes::new(),
                value: U256::zero(),
                salt_nonce: U256::zero(),
                use_balance: true,
                descendants: Some(gl_call::Descendants::Open(U256::zero())),
            },
        )
        .await
        .unwrap_err();
    let message = trap_message(error);
    assert!(
        message.contains("fee below_minimum"),
        "unexpected error: {message}"
    );

    assert!(test.context.data.accumulator.emissions.is_empty());
    assert!(test
        .context
        .data
        .accumulator
        .messages_value_decremented
        .is_zero());

    test.shutdown().await;
}

#[tokio::test]
async fn descendant_budget_is_included_in_the_balance_check() {
    let mut test = EmissionTestContext::with_balance(u32::MAX, 100, U256::one());
    let memory_before = test.context.limiter.get_remaining_memory();

    let error = test
        .wasi()
        .gl_call_emit_internal_message(
            grant_address(1),
            abi::entry::MainCallData {
                name: None,
                args: None,
                kwargs: None,
            },
            EmitInternalMessageArgs {
                value: U256::zero(),
                on: gl_call::On::Finalized,
                use_balance: true,
                fee_params: Some(valid_params()),
                descendants: Some(gl_call::Descendants::Open(U256::from(3))),
            },
        )
        .await
        .unwrap_err();

    assert_eq!(errno(error), generated::types::Errno::InsufficientBalance);
    assert!(test.context.data.accumulator.emissions.is_empty());
    assert_eq!(test.context.limiter.get_remaining_memory(), memory_before);
    assert_eq!(test.context.limiter.get_new_permanent_allocations(), 0);
    assert_eq!(
        test.context.data.accumulator.messages_value_decremented,
        U256::zero()
    );

    test.shutdown().await;
}

#[tokio::test]
async fn descendant_grants_are_forbidden_without_permission_or_in_nondet_mode() {
    for remove_permission in [true, false] {
        let mut test = EmissionTestContext::new(u32::MAX, 100);
        if remove_permission {
            test.context
                .data
                .conf
                .permissions
                .can_use_balance_for_message_fees = false;
        } else {
            test.context.data.conf.permissions.deterministic = false;
        }

        let error = test
            .wasi()
            .gl_call_emit_internal_message(
                grant_address(1),
                abi::entry::MainCallData {
                    name: None,
                    args: None,
                    kwargs: None,
                },
                EmitInternalMessageArgs {
                    value: U256::zero(),
                    on: gl_call::On::Finalized,
                    use_balance: true,
                    fee_params: Some(valid_params()),
                    descendants: Some(gl_call::Descendants::Open(U256::one())),
                },
            )
            .await
            .unwrap_err();

        assert_eq!(errno(error), generated::types::Errno::Forbidden);
        assert!(test.context.data.accumulator.emissions.is_empty());
        assert_eq!(
            test.context.data.accumulator.messages_value_decremented,
            U256::zero()
        );
        test.shutdown().await;
    }
}

#[tokio::test]
async fn repeated_descendant_grants_drain_the_contract_balance() {
    let mut test = EmissionTestContext::with_balance(u32::MAX, 100, U256::from(8));

    for _ in 0..2 {
        test.wasi()
            .gl_call_emit_internal_message(
                grant_address(1),
                abi::entry::MainCallData {
                    name: None,
                    args: None,
                    kwargs: None,
                },
                EmitInternalMessageArgs {
                    value: U256::zero(),
                    on: gl_call::On::Finalized,
                    use_balance: true,
                    fee_params: Some(valid_params()),
                    descendants: Some(gl_call::Descendants::Open(U256::from(3))),
                },
            )
            .await
            .unwrap();
    }

    let error = test
        .wasi()
        .gl_call_emit_internal_message(
            grant_address(1),
            abi::entry::MainCallData {
                name: None,
                args: None,
                kwargs: None,
            },
            EmitInternalMessageArgs {
                value: U256::zero(),
                on: gl_call::On::Finalized,
                use_balance: true,
                fee_params: Some(valid_params()),
                descendants: Some(gl_call::Descendants::Open(U256::from(3))),
            },
        )
        .await
        .unwrap_err();

    assert_eq!(errno(error), generated::types::Errno::InsufficientBalance);
    assert_eq!(test.context.data.accumulator.emissions.len(), 2);
    assert_eq!(
        test.context.data.accumulator.messages_value_decremented,
        U256::from(8)
    );

    test.shutdown().await;
}

#[tokio::test]
async fn allocation_funding_accepts_absent_descendants_and_rejects_explicit_descendants() {
    let mut test = EmissionTestContext::new(u32::MAX, 100);

    test.wasi()
        .gl_call_emit_internal_message(
            grant_address(1),
            abi::entry::MainCallData {
                name: None,
                args: None,
                kwargs: None,
            },
            EmitInternalMessageArgs {
                value: U256::zero(),
                on: gl_call::On::Finalized,
                use_balance: false,
                fee_params: None,
                descendants: None,
            },
        )
        .await
        .unwrap();

    for descendants in [
        gl_call::Descendants::Open(U256::zero()),
        gl_call::Descendants::Pinned(vec![]),
    ] {
        let error = test
            .wasi()
            .gl_call_emit_internal_message(
                grant_address(1),
                abi::entry::MainCallData {
                    name: None,
                    args: None,
                    kwargs: None,
                },
                EmitInternalMessageArgs {
                    value: U256::zero(),
                    on: gl_call::On::Finalized,
                    use_balance: false,
                    fee_params: None,
                    descendants: Some(descendants),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(errno(error), generated::types::Errno::Inval);
    }

    assert_eq!(test.context.data.accumulator.emissions.len(), 1);
    test.shutdown().await;
}

#[tokio::test]
async fn rejected_descendant_grant_has_no_emission_reservation_or_fee_effect() {
    let mut test = EmissionTestContext::new(u32::MAX, 100);
    let memory_before = test.context.limiter.get_remaining_memory();
    let node = internal_allocation(1, 1, gl_call::On::Finalized, ROOT_PARENT);

    let error = test
        .wasi()
        .gl_call_emit_internal_message(
            grant_address(1),
            abi::entry::MainCallData {
                name: None,
                args: None,
                kwargs: None,
            },
            EmitInternalMessageArgs {
                value: U256::zero(),
                on: gl_call::On::Finalized,
                use_balance: true,
                fee_params: Some(valid_params()),
                descendants: Some(gl_call::Descendants::Pinned(vec![node.clone(), node])),
            },
        )
        .await
        .unwrap_err();

    assert!(
        trap_message(error).contains("fee descendant_grant tree"),
        "unexpected grant error"
    );
    assert!(test.context.data.accumulator.emissions.is_empty());
    assert_eq!(test.context.limiter.get_remaining_memory(), memory_before);
    assert_eq!(test.context.limiter.get_new_permanent_allocations(), 0);
    assert_eq!(
        test.context.data.accumulator.messages_value_decremented,
        U256::zero()
    );
    let consumed = test
        .context
        .data
        .supervisor
        .shared_data
        .data_fees_limit
        .consumed()
        .await;
    assert_eq!(consumed.message_fee, U256::zero());
    assert_eq!(consumed.message_receipt, U256::zero());

    test.shutdown().await;
}

#[tokio::test]
async fn descendant_budget_overflow_has_no_emission_reservation_or_fee_effect() {
    let mut test = EmissionTestContext::new(u32::MAX, 100);
    let memory_before = test.context.limiter.get_remaining_memory();

    let error = test
        .wasi()
        .gl_call_emit_internal_message(
            grant_address(1),
            abi::entry::MainCallData {
                name: None,
                args: None,
                kwargs: None,
            },
            EmitInternalMessageArgs {
                value: U256::zero(),
                on: gl_call::On::Finalized,
                use_balance: true,
                fee_params: Some(valid_params()),
                descendants: Some(gl_call::Descendants::Open(U256::MAX)),
            },
        )
        .await
        .unwrap_err();

    assert!(
        trap_message(error).contains("fee descendant_grant budget"),
        "unexpected grant error"
    );
    assert!(test.context.data.accumulator.emissions.is_empty());
    assert_eq!(test.context.limiter.get_remaining_memory(), memory_before);
    assert_eq!(test.context.limiter.get_new_permanent_allocations(), 0);
    assert_eq!(
        test.context.data.accumulator.messages_value_decremented,
        U256::zero()
    );
    let consumed = test
        .context
        .data
        .supervisor
        .shared_data
        .data_fees_limit
        .consumed()
        .await;
    assert_eq!(consumed.message_fee, U256::zero());
    assert_eq!(consumed.message_receipt, U256::zero());

    test.shutdown().await;
}

#[tokio::test]
async fn emissions_of_every_kind_share_one_cap() {
    let filler = domain::ExecutionEmission::Event {
        topics: Vec::new(),
        blob: calldata::Map::new().into(),
        storage_fee: U256::zero(),
    };
    let cap: usize = top_limits::EMISSIONS.into_int_comptime();
    for emission in MessageEmission::ALL.map(Some).into_iter().chain([None]) {
        let mut test = EmissionTestContext::new(u32::MAX, 100);
        test.context.data.accumulator.emissions = vec![filler.clone(); cap - 1];

        let mut emit = async |test: &mut EmissionTestContext| match emission {
            Some(emission) => test.emit_message(emission).await,
            None => {
                test.wasi()
                    .gl_call_emit_event(Vec::new(), calldata::Map::new().into())
                    .await
            }
        };
        emit(&mut test).await.unwrap();
        let memory = test.context.limiter.get_remaining_memory();
        let error = trap_message(emit(&mut test).await.unwrap_err());

        assert!(error.contains("out_of emissions"), "{emission:?}: {error}");
        assert_eq!(test.context.data.accumulator.emissions.len(), cap);
        assert_eq!(test.context.limiter.get_remaining_memory(), memory);
        test.shutdown().await;
    }
}

#[tokio::test]
async fn event_rejected_by_memory_is_not_appended_or_charged() {
    let mut test = EmissionTestContext::new(0, 1);

    let error = test
        .wasi()
        .gl_call_emit_event(Vec::new(), calldata::Map::new().into())
        .await
        .unwrap_err();

    let message = trap_message(error);
    assert!(
        message.contains("out_of memory"),
        "unexpected error: {message}"
    );
    assert!(test.context.data.accumulator.emissions.is_empty());
    assert_eq!(
        test.context
            .data
            .supervisor
            .shared_data
            .data_fees_limit
            .remaining()
            .await,
        std::collections::BTreeMap::from([("test".to_owned(), U256::from(1))])
    );

    test.shutdown().await;
}

#[tokio::test]
async fn event_rejected_by_fee_is_not_appended_and_releases_memory() {
    let mut test = EmissionTestContext::new(u32::MAX, 0);
    let memory_before = test.context.limiter.get_remaining_memory();

    let error = test
        .wasi()
        .gl_call_emit_event(Vec::new(), calldata::Map::new().into())
        .await
        .unwrap_err();

    let message = trap_message(error);
    assert!(
        message.contains("out_of receipt event"),
        "unexpected error: {message}"
    );
    assert!(test.context.data.accumulator.emissions.is_empty());
    assert_eq!(test.context.limiter.get_remaining_memory(), memory_before);
    assert_eq!(test.context.limiter.get_new_permanent_allocations(), 0);
    assert_eq!(
        test.context
            .data
            .supervisor
            .shared_data
            .data_fees_limit
            .consumed()
            .await
            .event,
        U256::zero()
    );

    test.shutdown().await;
}

// ---------------------------------------------------------------------------
// gl_call decodes straight from the wire: `Maybe` payloads stay unparsed.
// ---------------------------------------------------------------------------

fn nested_blob() -> calldata::Map<calldata::Value> {
    calldata::Map::from([
        (
            "list".to_owned(),
            calldata::Value::Array(vec![
                calldata::Value::Number(num_bigint::BigInt::from(7)),
                calldata::Value::Bool(true),
                calldata::Value::Null,
            ]),
        ),
        (
            "nested".to_owned(),
            calldata::Value::Map(calldata::Map::from([(
                "deep".to_owned(),
                calldata::Value::Str("value".to_owned()),
            )])),
        ),
    ])
}

pub(super) async fn gl_call_wire(
    test: &mut EmissionTestContext,
    request: &[u8],
) -> Result<generated::types::Fd, generated::types::Error> {
    let mut guest = request.to_vec();
    let len = u32::try_from(guest.len()).unwrap();
    let mut mem = wiggle::GuestMemory::Unshared(&mut guest);

    test.wasi()
        .gl_call(&mut mem, wiggle::GuestPtr::new(0), len)
        .await
}

fn assert_checked<T: std::fmt::Debug>(
    maybe: &calldata::unparsed::Maybe<T>,
    what: &str,
) -> calldata::unparsed::Raw {
    match maybe {
        calldata::unparsed::Maybe::Checked(raw) => raw.clone(),
        calldata::unparsed::Maybe::Materialized(_) => panic!("{what} was materialized: {maybe:?}"),
    }
}

fn flat_argument_request(deploy: bool) -> (Vec<u8>, u32) {
    let calldata = abi::entry::MainDeployData {
        args: Some(vec![calldata::Value::Null; 16_384].into()),
        kwargs: Some(
            (0..1024)
                .map(|i| (format!("k{i}"), calldata::Value::Null))
                .collect::<calldata::Map<_>>()
                .into(),
        ),
    };
    let params = valid_params();
    let memory = memory_limiter_consts::EXECUTION_EMISSION_BASE_SIZE
        + u32::try_from(calldata::encode_obj(&calldata).len()).unwrap()
        + u32::try_from(params.rotations.len()).unwrap()
            * memory_limiter_consts::MESSAGE_FEE_ROTATION_ELEMENT_SIZE;
    let request = if deploy {
        gl_call::Message::EmitInternalDeployMessage {
            calldata,
            code: bytes::Bytes::new(),
            value: U256::zero(),
            on: gl_call::On::Finalized,
            salt_nonce: U256::zero(),
            use_balance: true,
            fee_params: Some(params),
            descendants: None,
        }
    } else {
        gl_call::Message::EmitInternalMessage {
            address: grant_address(1),
            calldata: abi::entry::MainCallData {
                name: None,
                args: calldata.args,
                kwargs: calldata.kwargs,
            },
            value: U256::zero(),
            on: gl_call::On::Finalized,
            use_balance: true,
            fee_params: Some(params),
            descendants: None,
        }
    };
    (calldata::encode_obj(&request), memory)
}

#[tokio::test]
async fn gl_call_flat_arguments_fit_their_wire_budget_and_preserve_the_execution_hash() {
    for deploy in [false, true] {
        let (request, memory) = flat_argument_request(deploy);
        let mut test = EmissionTestContext::new(memory, 1);
        gl_call_wire(&mut test, &request).await.unwrap();

        assert_eq!(test.context.limiter.get_remaining_memory(), 0);
        assert_eq!(test.context.limiter.get_new_permanent_allocations(), memory);
        let [stored] = &test.context.data.accumulator.emissions[..] else {
            panic!("expected one emission");
        };
        let mut eager = stored.clone();
        let (args, kwargs) = match &mut eager {
            domain::ExecutionEmission::InternalMessage { calldata, .. } => {
                (&mut calldata.args, &mut calldata.kwargs)
            }
            domain::ExecutionEmission::InternalDeployMessage { calldata, .. } => {
                (&mut calldata.args, &mut calldata.kwargs)
            }
            other => panic!("unexpected emission: {other:?}"),
        };
        assert_checked(args.as_ref().unwrap(), "flat args");
        assert_checked(kwargs.as_ref().unwrap(), "flat kwargs");
        *args = Some(args.take().unwrap().materialize().unwrap().into());
        *kwargs = Some(kwargs.take().unwrap().materialize().unwrap().into());
        assert_eq!(calldata::encode_obj(stored), calldata::encode_obj(&eager));

        let report = |emission| {
            let mut result = rt::vm::FullResult::empty_from(rt::vm::RunOk::empty_return());
            result.emissions = vec![emission];
            host::FullResult::new(
                result,
                bytes::Bytes::new(),
                None,
                Default::default(),
                Default::default(),
                U256::zero(),
                Vec::new(),
            )
            .reported
        };
        assert_eq!(
            report(stored.clone()).execution_hash,
            report(eager).execution_hash
        );
        let consumed = test
            .context
            .data
            .supervisor
            .shared_data
            .data_fees_limit
            .consumed()
            .await;
        assert_eq!(consumed.message_fee, U256::zero());
        assert_eq!(consumed.message_receipt, U256::one());
        assert_eq!(
            test.context.data.accumulator.messages_value_decremented,
            U256::one()
        );
        test.shutdown().await;
    }
}

#[tokio::test]
async fn gl_call_flat_arguments_over_budget_have_no_effects() {
    for deploy in [false, true] {
        let (request, memory) = flat_argument_request(deploy);
        let mut test = EmissionTestContext::new(memory - 1, 1);
        let error = gl_call_wire(&mut test, &request).await.unwrap_err();

        assert!(trap_message(error).contains("out_of memory"));
        assert!(test.context.data.accumulator.emissions.is_empty());
        assert_eq!(test.context.limiter.get_remaining_memory(), memory - 1);
        assert_eq!(test.context.limiter.get_new_permanent_allocations(), 0);
        assert_eq!(
            test.context.data.accumulator.messages_value_decremented,
            U256::zero()
        );
        let fees = &test.context.data.supervisor.shared_data.data_fees_limit;
        assert_eq!(fees.remaining().await["test"], U256::one());
        let consumed = fees.consumed().await;
        assert_eq!(consumed.message_fee, U256::zero());
        assert_eq!(consumed.message_receipt, U256::zero());
        test.shutdown().await;
    }
}

#[tokio::test]
async fn gl_call_event_retains_the_blob_as_validated_wire_bytes() {
    let mut test = EmissionTestContext::new(u32::MAX, 1_000_000);
    let blob = nested_blob();
    let request = calldata::encode_obj(&gl_call::Message::EmitEvent {
        topics: calldata::LenLimitedVec::new(vec![bytes::Bytes::from_static(&[7u8; 32])]),
        blob: blob.clone().into(),
    });

    gl_call_wire(&mut test, &request).await.unwrap();

    let emissions = &test.context.data.accumulator.emissions;
    let [domain::ExecutionEmission::Event {
        topics,
        blob: stored,
        ..
    }] = &emissions[..]
    else {
        panic!("unexpected emissions: {emissions:?}");
    };
    assert_eq!(topics, &[bytes::Bytes::from_static(&[7u8; 32])]);
    let raw = assert_checked(stored, "event blob");
    assert_eq!(
        raw.0.as_ref(),
        calldata::encode(&calldata::Value::Map(blob)).as_slice()
    );

    test.shutdown().await;
}

#[tokio::test]
async fn gl_call_internal_message_retains_calldata_args_as_validated_wire_bytes() {
    let mut test = EmissionTestContext::new(u32::MAX, 1_000_000);
    let arg = calldata::Value::Map(nested_blob());
    let args = vec![arg.clone(), calldata::Value::Str("plain".to_owned())];
    let kwargs = calldata::Map::from([("kw".to_owned(), arg)]);
    let request = calldata::encode_obj(&gl_call::Message::EmitInternalMessage {
        address: grant_address(1),
        calldata: abi::entry::MainCallData {
            name: None,
            args: Some(args.clone().into()),
            kwargs: Some(kwargs.clone().into()),
        },
        value: U256::zero(),
        on: gl_call::On::Finalized,
        use_balance: false,
        fee_params: None,
        descendants: None,
    });

    gl_call_wire(&mut test, &request).await.unwrap();

    let emissions = &test.context.data.accumulator.emissions;
    let [domain::ExecutionEmission::InternalMessage {
        calldata: stored, ..
    }] = &emissions[..]
    else {
        panic!("unexpected emissions: {emissions:?}");
    };
    assert_eq!(
        assert_checked(stored.args.as_ref().unwrap(), "args")
            .0
            .as_ref(),
        calldata::encode_obj(&args).as_slice()
    );
    assert_eq!(
        assert_checked(stored.kwargs.as_ref().unwrap(), "kwargs")
            .0
            .as_ref(),
        calldata::encode_obj(&kwargs).as_slice()
    );

    test.shutdown().await;
}

#[tokio::test]
async fn gl_call_rejects_a_truncated_request_without_emitting() {
    let mut test = EmissionTestContext::new(u32::MAX, 1_000_000);
    let request = calldata::encode_obj(&gl_call::Message::EmitEvent {
        topics: Default::default(),
        blob: nested_blob().into(),
    });

    let error = gl_call_wire(&mut test, &request[..request.len() / 2])
        .await
        .unwrap_err();

    assert_eq!(errno(error), generated::types::Errno::Inval);
    assert!(
        test.context.data.accumulator.emissions.is_empty(),
        "unexpected emissions: {:?}",
        test.context.data.accumulator.emissions
    );

    test.shutdown().await;
}

#[test]
fn nondet_ram_preflight_preserves_the_fallback_budget() {
    let memory_error = NondetOutput::vm_error(public_abi::VmError::out_of().memory().val());
    let fee_error = NondetOutput::vm_error(public_abi::VmError::out_of().receipt().nondet_output());
    let budget = memory_error
        .preflight_ram_size()
        .max(fee_error.preflight_ram_size()) as u32;
    let limiter = rt::memlimiter::Limiter::with_limit(budget);

    preflight_nondet_output_ram(&limiter, &memory_error, &fee_error).unwrap();

    assert_eq!(limiter.get_remaining_memory(), budget);
    assert_eq!(limiter.get_new_permanent_allocations(), 0);
}

#[test]
fn nondet_ram_preflight_rejects_a_budget_without_room_for_an_error() {
    let memory_error = NondetOutput::vm_error(public_abi::VmError::out_of().memory().val());
    let fee_error = NondetOutput::vm_error(public_abi::VmError::out_of().receipt().nondet_output());
    let required = memory_error
        .preflight_ram_size()
        .max(fee_error.preflight_ram_size()) as u32;
    let limiter = rt::memlimiter::Limiter::with_limit(required - 1);

    assert!(preflight_nondet_output_ram(&limiter, &memory_error, &fee_error).is_err());
    assert_eq!(limiter.get_remaining_memory(), required - 1);
}

#[test]
fn oversized_nondet_output_is_replaced_and_permanently_charged() {
    let memory_error = NondetOutput::vm_error(public_abi::VmError::out_of().memory().val());
    let oversized = NondetOutput::vm_error(public_abi::VmError(std::borrow::Cow::Owned(
        "x".repeat(256),
    )));
    let budget = memory_error.allocation_size() as u32;
    let limiter = rt::memlimiter::Limiter::with_limit(budget);

    let (output, allocation) = reserve_nondet_output(&limiter, oversized, &memory_error).unwrap();
    assert_eq!(output.encoded, memory_error.encoded);
    allocation.commit();

    assert_eq!(limiter.get_remaining_memory(), 0);
    assert_eq!(limiter.get_new_permanent_allocations(), budget);
}

#[test]
fn nondet_cap_replacement_preserves_a_fatal_leader_rejection() {
    let memory_error = NondetOutput::vm_error(public_abi::VmError::out_of().memory().val());
    let error = public_abi::VmError(std::borrow::Cow::Owned("x".repeat(256)));
    let encoded = rt::vm::ContractOutcome::VMError(error.clone(), None).encode();
    let rejected = NondetOutput {
        result: rt::vm::RunOk::FatalVMError(error, None),
        encoded,
    };
    let limiter = rt::memlimiter::Limiter::with_limit(memory_error.allocation_size() as u32);

    let (output, _) = reserve_nondet_output(&limiter, rejected, &memory_error).unwrap();

    assert!(matches!(output.result, rt::vm::RunOk::FatalVMError(..)));
    assert_eq!(output.encoded, memory_error.encoded);
}

#[tokio::test]
async fn nondet_fee_preflight_fails_before_consuming_the_fallback_fee() {
    let memory_error = NondetOutput::vm_error(public_abi::VmError::out_of().memory().val());
    let fee_error = NondetOutput::vm_error(public_abi::VmError::out_of().receipt().nondet_output());
    let required = fee_error.encoded.as_slice().len() as u64;
    let fees = nondet_fees(required - 1);

    assert!(
        preflight_nondet_output_fees(&fees, &memory_error, &fee_error)
            .await
            .is_err()
    );
    assert_eq!(
        fees.remaining().await,
        std::collections::BTreeMap::from([("test".to_owned(), U256::from(required - 1))])
    );
    assert_eq!(fees.consumed().await.nondet_output, U256::zero());
}

#[tokio::test]
async fn nondet_fee_preflight_checks_the_memory_error_with_non_monotone_fees() {
    let memory_error = NondetOutput::vm_error(public_abi::VmError::out_of().memory().val());
    let fee_error = NondetOutput::vm_error(public_abi::VmError::out_of().receipt().nondet_output());
    let fee_error_len = fee_error.encoded.as_slice().len();
    let fees = nondet_fees_with_delta(
        0,
        &format!("\\attrs = if attrs.outputLength < {fee_error_len} then 1 else 0"),
    );

    assert!(fees
        .can_consume_nondet_output(fee_error_len as u64)
        .await
        .unwrap());
    assert!(
        preflight_nondet_output_fees(&fees, &memory_error, &fee_error)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn over_cap_nondet_payload_is_replaced_before_publication() {
    let memory_error = NondetOutput::vm_error(public_abi::VmError::out_of().memory().val());
    let fee_error = NondetOutput::vm_error(public_abi::VmError::out_of().receipt().nondet_output());
    let oversized = NondetOutput::vm_error(public_abi::VmError(std::borrow::Cow::Owned(
        "x".repeat(256),
    )));
    let fee_error_len = fee_error.encoded.as_slice().len() as u64;
    let memory_budget = oversized.allocation_size() as u32;
    let limiter = rt::memlimiter::Limiter::with_limit(memory_budget);
    let fees = nondet_fees(fee_error_len);

    let output = charge_nondet_output(&limiter, &fees, oversized, &memory_error, &fee_error)
        .await
        .unwrap();

    assert_eq!(output.encoded, fee_error.encoded);
    assert_eq!(
        limiter.get_remaining_memory(),
        memory_budget - fee_error.allocation_size() as u32
    );
    assert_eq!(
        fees.remaining().await,
        std::collections::BTreeMap::from([("test".to_owned(), U256::zero())])
    );
    assert_eq!(
        fees.consumed().await.nondet_output,
        U256::from(fee_error_len)
    );
}

#[tokio::test]
async fn fee_capped_nondet_output_still_fits_a_readable_fd() {
    let memory_error = NondetOutput::vm_error(public_abi::VmError::out_of().memory().val());
    let fee_error = NondetOutput::vm_error(public_abi::VmError::out_of().receipt().nondet_output());
    let oversized = NondetOutput::vm_error(public_abi::VmError(std::borrow::Cow::Owned(
        "x".repeat(256),
    )));
    let budget = memory_error
        .preflight_ram_size()
        .max(fee_error.preflight_ram_size()) as u32;
    let limiter = rt::memlimiter::Limiter::with_limit(budget);
    let fees = nondet_fees(fee_error.encoded.as_slice().len() as u64);

    preflight_nondet_output_ram(&limiter, &memory_error, &fee_error).unwrap();
    let output = charge_nondet_output(&limiter, &fees, oversized, &memory_error, &fee_error)
        .await
        .unwrap();
    assert_eq!(output.encoded, fee_error.encoded);

    let mut vfs = vfs::VFS::new(Vec::new(), limiter.clone()).unwrap();
    vfs.place_content(vfs::FileContents::from(output.encoded.into_bytes()))
        .unwrap();
    assert_eq!(limiter.get_remaining_memory(), 0);
}

#[tokio::test]
async fn nondet_fee_cap_takes_precedence_when_both_caps_are_exceeded() {
    let memory_error = NondetOutput::vm_error(public_abi::VmError::out_of().memory().val());
    let fee_error = NondetOutput::vm_error(public_abi::VmError::out_of().receipt().nondet_output());
    let oversized = NondetOutput::vm_error(public_abi::VmError(std::borrow::Cow::Owned(
        "x".repeat(256),
    )));
    let limiter = rt::memlimiter::Limiter::with_limit(
        memory_error
            .preflight_ram_size()
            .max(fee_error.preflight_ram_size()) as u32,
    );
    let fees = nondet_fees(fee_error.encoded.as_slice().len() as u64);

    let output = charge_nondet_output(&limiter, &fees, oversized, &memory_error, &fee_error)
        .await
        .unwrap();

    assert_eq!(output.encoded, fee_error.encoded);
}

#[test]
fn validator_treats_a_post_cap_leader_mismatch_as_a_leader_fault() {
    let proposed = NondetOutput::vm_error(public_abi::VmError::timeout());
    let capped = NondetOutput::vm_error(public_abi::VmError::out_of().memory().val());

    assert!(validate_leader_output_after_caps(&proposed.encoded, &proposed.encoded).is_ok());
    assert_eq!(
        validate_leader_output_after_caps(&capped.encoded, &proposed.encoded).unwrap_err(),
        malformed()
    );
}

#[test]
fn a_slot_access_may_end_at_the_slot_end() {
    assert!(slot_access_fits(0, 0));
    assert!(slot_access_fits(1, u32::MAX));
    assert!(slot_access_fits(u32::MAX - 1, 2));
    assert!(
        slot_access_fits(u32::MAX, 1),
        "the last octet is addressable"
    );
}

#[test]
fn a_slot_access_may_not_run_past_the_slot_end() {
    assert!(!slot_access_fits(u32::MAX, 2));
    assert!(!slot_access_fits(2, u32::MAX));
    assert!(!slot_access_fits(u32::MAX, u32::MAX));
}

#[test]
fn balance_no_permission_is_forbidden() {
    let err = validate_balance_fee(false, true, Some(valid_params())).unwrap_err();
    assert_eq!(errno(err), generated::types::Errno::Forbidden);
}

#[test]
fn balance_without_params_is_inval() {
    let err = validate_balance_fee(true, true, None).unwrap_err();
    assert_eq!(errno(err), generated::types::Errno::Inval);
}

#[test]
fn params_without_use_balance_is_inval() {
    let err = validate_balance_fee(true, false, Some(valid_params())).unwrap_err();
    assert_eq!(errno(err), generated::types::Errno::Inval);
}

#[test]
fn empty_rotations_is_inval() {
    let mut p = valid_params();
    p.rotations.clear();
    let err = validate_balance_fee(true, true, Some(p)).unwrap_err();
    assert_eq!(errno(err), generated::types::Errno::Inval);
}

#[test]
fn zero_price_caps_are_inval() {
    for mutate in [
        (|p: &mut abi::fees::InternalMessageParams| p.max_price_gen_per_time_unit = U256::zero())
            as fn(&mut abi::fees::InternalMessageParams),
        |p| p.storage_fee_max_gas_price = U256::zero(),
        |p| p.receipt_fee_max_gas_price = U256::zero(),
    ] {
        let mut p = valid_params();
        mutate(&mut p);
        let err = validate_balance_fee(true, true, Some(p)).unwrap_err();
        assert_eq!(errno(err), generated::types::Errno::Inval);
    }
}

#[test]
fn mixed_zero_time_units_are_inval_without_descendants() {
    for (leader, validator) in [(U256::zero(), U256::one()), (U256::one(), U256::zero())] {
        let mut params = valid_params();
        params.leader_time_units_allocation = leader;
        params.validator_time_units_allocation = validator;
        let error = validate_balance_fee(true, true, Some(params)).unwrap_err();
        assert_eq!(errno(error), generated::types::Errno::Inval);
    }
}

#[test]
fn huge_magnitude_params_are_inval() {
    // Security-review N1 repro: passes the emptiness/zero checks, but the
    // 2^250 magnitudes would push messageFeeFloor past U256 and saturate the
    // evaluator's result to U256::MAX.
    let p = abi::fees::InternalMessageParams {
        leader_time_units_allocation: U256::one() << 250,
        validator_time_units_allocation: U256::one(),
        execution_budget_per_round: U256::zero(),
        rotations: vec![U256::zero()],
        max_price_gen_per_time_unit: U256::one() << 250,
        storage_fee_max_gas_price: U256::from(20),
        receipt_fee_max_gas_price: U256::from(20),
    };
    let err = validate_balance_fee(true, true, Some(p)).unwrap_err();
    assert_eq!(errno(err), generated::types::Errno::Inval);
}

#[test]
fn huge_rotations_entry_is_inval() {
    let mut p = valid_params();
    p.rotations[2] = U256::one() << 250;
    let err = validate_balance_fee(true, true, Some(p)).unwrap_err();
    assert_eq!(errno(err), generated::types::Errno::Inval);
}

#[test]
fn params_at_magnitude_bounds_pass() {
    let mut p = valid_params();
    p.max_price_gen_per_time_unit = (U256::one() << FEE_PARAM_PRICE_BITS) - 1;
    p.storage_fee_max_gas_price = (U256::one() << FEE_PARAM_PRICE_BITS) - 1;
    p.receipt_fee_max_gas_price = (U256::one() << FEE_PARAM_PRICE_BITS) - 1;
    p.execution_budget_per_round = (U256::one() << FEE_PARAM_PRICE_BITS) - 1;
    p.leader_time_units_allocation = (U256::one() << FEE_PARAM_COUNT_BITS) - 1;
    p.validator_time_units_allocation = (U256::one() << FEE_PARAM_COUNT_BITS) - 1;
    p.rotations = vec![(U256::one() << FEE_PARAM_COUNT_BITS) - 1; 5];
    let got = validate_balance_fee(true, true, Some(p.clone())).unwrap();
    assert_eq!(got, Some(p));
}

#[test]
fn valid_balance_params_pass_through() {
    let p = valid_params();
    let got = validate_balance_fee(true, true, Some(p.clone())).unwrap();
    assert_eq!(got, Some(p));
}

#[test]
fn no_balance_no_params_is_allocation_path() {
    let got = validate_balance_fee(true, false, None).unwrap();
    assert_eq!(got, None);
}

#[test]
fn non_null_resolve_selects_nested_path_before_local_spawn() {
    let payload = bytes::Bytes::from_static(b"route");
    let ours = genvm_common::version::CURRENT.major as u8;
    assert_eq!(
        call_contract_route(Some(payload.clone()), ours),
        CallContractRoute::Nested(payload)
    );
    assert_eq!(
        call_contract_route(None, ours),
        CallContractRoute::InProcess
    );
}

#[test]
fn a_major_this_line_does_not_serve_goes_to_the_manager() {
    let unservable = genvm_common::version::CURRENT.major as u8 + 1;
    let CallContractRoute::Nested(payload) = call_contract_route(None, unservable) else {
        panic!("a major this line cannot serve must not stay in-process");
    };
    let routing: genvm_modules_interfaces::ExecutorSelector =
        calldata::decode_obj(&payload).unwrap();
    assert_eq!(
        routing,
        genvm_modules_interfaces::ExecutorSelector::MajorOverride {
            major: unservable as u32
        }
    );
}

#[test]
fn call_contract_child_is_deterministic_only() {
    let parent = base::Permissions {
        deterministic: true,
        write_storage: true,
        send_messages: true,
        call_others: true,
        spawn_nondet: true,
        can_use_balance_for_message_fees: true,
    };
    let child = derive_call_contract_permissions(&parent);

    assert!(child.deterministic);
    assert!(child.call_others);
    assert!(!child.spawn_nondet);
    assert!(!child.write_storage);
    assert!(!child.send_messages);
    assert!(!child.can_use_balance_for_message_fees);
}

#[test]
fn nested_result_must_be_effect_free() {
    let reply = genvm_modules_interfaces::NestedRunReply {
        result: genvm_modules_interfaces::NestedRunResult {
            kind: genvm_modules_interfaces::ResultCode::Return,
            data: calldata::Value::Null.into(),
        },
        small_hash: bytes::Bytes::from(vec![1; 32]),
        effect_free: false,
    };

    assert!(nested_run_ok(reply).is_err());
}

// ---------------------------------------------------------------------------
// Leader-proposed nondet result validation.
//
// Every case below is leader-authored input on the validator path. None of them
// may trap: a trap would turn "the leader sent garbage" into a validator
// internal error (and a timeout vote), which is a leader-controlled way to
// silence validators. They must all resolve to a VMError the caller can turn
// into a disagreement.
// ---------------------------------------------------------------------------

fn leader_bytes(code: public_abi::ResultCode, payload: &[u8]) -> Vec<u8> {
    let mut res = vec![code as u8];
    res.extend_from_slice(payload);
    res
}

fn malformed() -> public_abi::VmError {
    public_abi::VmError::leader_fault()
        .nondet_output()
        .malformed()
}

#[test]
fn leader_empty_result_is_absent() {
    assert_eq!(
        parse_leader_result(&[]).unwrap_err(),
        public_abi::VmError::leader_fault().nondet_output().absent()
    );
}

#[test]
fn leader_unknown_result_code_is_malformed() {
    for code in [7u8, 0x80, 0xff] {
        assert_eq!(parse_leader_result(&[code]).unwrap_err(), malformed());
    }
}

#[test]
fn leader_internal_error_code_is_malformed() {
    // A proposable result admits only 0/1/2; the host-facing codes share the
    // numbering but are never proposable.
    for code in [
        crate::host::host_fns::ResultCode::InternalError,
        crate::host::host_fns::ResultCode::FatalVmError,
    ] {
        assert_eq!(parse_leader_result(&[code as u8]).unwrap_err(), malformed());
    }
}

#[test]
fn fatal_leader_outcome_cannot_be_published() {
    let result = rt::vm::RunOk::FatalVMError(public_abi::VmError::timeout(), None);

    assert!(leader_outcome_for_publication(result).is_err());
}

#[test]
fn leader_timeout_is_a_fatal_leader_fault() {
    let data = leader_bytes(public_abi::ResultCode::VmError, b"timeout");
    let proposal = leader_proposal_for_validation(&data);

    assert!(matches!(proposal, LeaderProposal::Rejected(..)));
    let (result, encoded) = proposal.into_result_and_encoding();
    let rt::vm::RunOk::FatalVMError(error, _) = result else {
        panic!("expected a fatal leader fault, got {result:?}");
    };
    assert_eq!(error, malformed());
    assert_eq!(
        encoded,
        rt::vm::ContractOutcome::VMError(malformed(), None).encode()
    );
}

#[test]
fn malformed_leader_outcome_is_rejected_and_charged_as_a_vm_error() {
    let proposal =
        leader_proposal_for_validation(&[crate::host::host_fns::ResultCode::FatalVmError as u8]);

    assert!(matches!(proposal, LeaderProposal::Rejected(..)));

    let (returned, encoded) = proposal.into_result_and_encoding();

    assert!(matches!(returned, rt::vm::RunOk::FatalVMError(..)));
    assert_eq!(encoded.as_slice()[0], public_abi::ResultCode::VmError as u8);
}

#[test]
fn leader_return_with_invalid_calldata_is_malformed() {
    // The hole this closes: the executor used to pass the `Return` payload
    // through undecoded, so bytes like these reached the execution hash before
    // the guest SDK ever got a chance to reject them.
    let data = leader_bytes(public_abi::ResultCode::Return, &[0xff, 0xff, 0xff]);
    assert_eq!(parse_leader_result(&data).unwrap_err(), malformed());
}

#[test]
fn leader_return_with_trailing_bytes_is_malformed() {
    let mut payload = calldata::encode(&calldata::Value::Null);
    payload.push(0x00);
    let data = leader_bytes(public_abi::ResultCode::Return, &payload);
    assert_eq!(parse_leader_result(&data).unwrap_err(), malformed());
}

#[test]
fn leader_return_exceeding_depth_limit_is_malformed() {
    // The undecoded `Return` path bypasses the decoder's depth limit entirely.
    let mut v = calldata::Value::Null;
    for _ in 0..200 {
        v = calldata::Value::Array(vec![v]);
    }
    let data = leader_bytes(public_abi::ResultCode::Return, &calldata::encode(&v));
    assert_eq!(parse_leader_result(&data).unwrap_err(), malformed());
}

#[test]
fn leader_valid_return_is_preserved_bytewise() {
    let value = calldata::Value::Str("ok".to_owned());
    let payload = calldata::encode(&value);
    let data = leader_bytes(public_abi::ResultCode::Return, &payload);

    let got = parse_leader_result(&data).unwrap();
    // Validation must not re-encode: the accepted result has to round-trip to the
    // exact bytes the leader proposed, or validators would hash a different
    // value than the one they agreed to.
    assert_eq!(got.encode().into_bytes().as_ref(), data);
}

#[test]
fn leader_user_error_with_invalid_calldata_is_malformed() {
    let data = leader_bytes(public_abi::ResultCode::UserError, &[0xff, 0xff]);
    assert_eq!(parse_leader_result(&data).unwrap_err(), malformed());
}

#[test]
fn leader_valid_user_error_passes() {
    let payload = calldata::encode(&calldata::Value::Str("boom".to_owned()));
    let data = leader_bytes(public_abi::ResultCode::UserError, &payload);
    assert_eq!(
        parse_leader_result(&data)
            .unwrap()
            .encode()
            .into_bytes()
            .as_ref(),
        data
    );
}

#[test]
fn leader_vm_error_not_utf8_is_malformed() {
    let data = leader_bytes(public_abi::ResultCode::VmError, &[0xff, 0xfe]);
    assert_eq!(parse_leader_result(&data).unwrap_err(), malformed());
}

#[test]
fn leader_vm_error_off_trie_code_is_malformed() {
    // A leader may not invent error codes: the public code must come from the
    // `vm_error` trie.
    for code in [
        "i_made_this_up",
        "timeou",
        "timeoutx",
        "out_of",
        "out_of nonsense",
        "exit_code",
        "exit_code notanumber",
        "exit_code 99999999999999999999",
        "wasm_trap not_a_trap",
        "",
    ] {
        let data = leader_bytes(public_abi::ResultCode::VmError, code.as_bytes());
        assert_eq!(
            parse_leader_result(&data).unwrap_err(),
            malformed(),
            "code {code:?} should be rejected"
        );
    }
}

#[test]
fn leader_vm_error_on_trie_code_passes() {
    for code in [
        "forbidden",
        "out_of storage",
        "out_of memory",
        "out_of memory wasm_memory",
        "invalid_contract",
        "invalid_contract wasm linking",
        "exit_code 1",
        "exit_code -1",
        "wasm_trap",
        "wasm_trap unreachable",
    ] {
        let data = leader_bytes(public_abi::ResultCode::VmError, code.as_bytes());
        let got = parse_leader_result(&data)
            .unwrap_or_else(|e| panic!("code {code:?} should be accepted, got {e:?}"));
        assert_eq!(got.encode().into_bytes().as_ref(), data);
    }
}

#[test]
fn leader_vm_error_with_detail_is_malformed() {
    // The nondet result channel is detail-free: an honest leader strips its own
    // detail before publishing, so a proposal carrying one is malformed -- not
    // something to strip and accept. Accepting it would reopen a free-form byte
    // channel into the execution hash.
    for code in [
        "timeout # took too long",
        "made_up # detail",
        "timeout # ",
        " # ",
    ] {
        let data = leader_bytes(public_abi::ResultCode::VmError, code.as_bytes());
        assert_eq!(
            parse_leader_result(&data).unwrap_err(),
            malformed(),
            "code {code:?} should be rejected for carrying a detail"
        );
    }
}

#[test]
fn leader_vm_error_exit_code_must_be_canonical() {
    // `+7` and `007` parse as 7, so accepting them would let several
    // byte-different codes name the same error and hash differently.
    for code in [
        "exit_code +7",
        "exit_code 007",
        "exit_code -0",
        "exit_code 2147483648",
    ] {
        let data = leader_bytes(public_abi::ResultCode::VmError, code.as_bytes());
        assert_eq!(
            parse_leader_result(&data).unwrap_err(),
            malformed(),
            "code {code:?} should be rejected as non-canonical"
        );
    }

    for code in [
        "exit_code 0",
        "exit_code 7",
        "exit_code -7",
        "exit_code 2147483647",
    ] {
        let data = leader_bytes(public_abi::ResultCode::VmError, code.as_bytes());
        assert!(
            parse_leader_result(&data).is_ok(),
            "code {code:?} should be accepted"
        );
    }
}

#[test]
fn leader_vm_error_detail_is_rejected_before_the_namespace_remap() {
    // The one branch interaction the two checks have: a derived-namespace code
    // carrying a detail is `malformed`, not a remap. Order matters because the
    // remap hashes the whole proposed string, so running it first would fold an
    // attacker-chosen detail into the derived code.
    for code in [
        "leader_fault nondet_output malformed # x",
        "leader_fault nondet_output absent # x",
    ] {
        let data = leader_bytes(public_abi::ResultCode::VmError, code.as_bytes());
        assert_eq!(
            parse_leader_result(&data).unwrap_err(),
            malformed(),
            "code {code:?}: the detail check must win"
        );
    }
}

#[test]
fn leader_empty_payloads_are_malformed() {
    // A bare result code with no payload: `Return`/`UserError` need at least the
    // encoding of some value, so the empty tail fails the decoder.
    for code in [
        public_abi::ResultCode::Return,
        public_abi::ResultCode::UserError,
    ] {
        assert_eq!(
            parse_leader_result(&leader_bytes(code, &[])).unwrap_err(),
            malformed(),
            "{code:?} with an empty payload should be rejected"
        );
    }
}

#[test]
fn leader_user_error_malformed_payloads_match_return() {
    // `UserError` shares `Return`'s branch shape and must reject the same
    // payloads -- trailing bytes and over-deep nesting included.
    let mut trailing = calldata::encode(&calldata::Value::Null);
    trailing.push(0x00);

    let mut deep = calldata::Value::Null;
    for _ in 0..200 {
        deep = calldata::Value::Array(vec![deep]);
    }

    for payload in [trailing, calldata::encode(&deep)] {
        let data = leader_bytes(public_abi::ResultCode::UserError, &payload);
        assert_eq!(parse_leader_result(&data).unwrap_err(), malformed());
    }
}

#[test]
fn leader_vm_error_in_derived_namespace_is_remapped() {
    // A proposal must never be byte-equal to what a validator derives from
    // rejecting it, or "the leader proposed X" and "the proposal was rejected
    // as X" would be indistinguishable.
    for code in [
        "leader_fault nondet_output absent",
        "leader_fault nondet_output",
        "leader_fault nondet_output malformed",
        "leader_fault nondet_output uses_this_error abcdef",
        "leader_fault nondet_output whatever it wants",
        "leader_fault nondet_output absent extra",
    ] {
        let data = leader_bytes(public_abi::ResultCode::VmError, code.as_bytes());
        let err = parse_leader_result(&data).unwrap_err();

        assert_eq!(
            err,
            rt::errors::vm_error_for_leader_use_this_error(code),
            "code {code:?} should be remapped out of the derived namespace"
        );
        assert_ne!(
            err.0, code,
            "the derived outcome must not be byte-equal to the proposal"
        );
    }
}

#[test]
fn derived_outcomes_are_not_proposable_verbatim() {
    // Feeding a validator-derived outcome back in as a proposal must be
    // rejected again -- the namespace is closed under this loop, which is what
    // the `fix_point` sentinel exists for.
    for seed in ["", "timeout", "leader_fault nondet_output malformed"] {
        let derived = rt::errors::vm_error_for_leader_use_this_error(seed);
        let data = leader_bytes(public_abi::ResultCode::VmError, derived.0.as_bytes());
        assert!(
            parse_leader_result(&data).is_err(),
            "derived outcome {:?} must not be proposable",
            derived.0
        );
    }
}

#[test]
fn leader_vm_error_derived_entry_code_is_malformed() {
    // `malformed_entry` is an executor-derived outcome, so a leader may not
    // claim it as its own result.
    let code = public_abi::VmError::malformed_entry();
    let data = leader_bytes(public_abi::ResultCode::VmError, code.0.as_bytes());
    assert_eq!(parse_leader_result(&data).unwrap_err(), malformed());
}

#[test]
fn proposable_generated_trie_codes_are_accepted() {
    // Guards against codegen drift: adding a `vm_error` trie entry without
    // regenerating `is_valid` would silently make a legitimate leader code
    // unproposable. Mirrors the constructors the generator emits.
    //
    // Derived outcomes and fatal timeouts are never proposable.
    let codes = [
        public_abi::VmError::forbidden(),
        public_abi::VmError::wasm_trap().val(),
        public_abi::VmError::wasm_trap().unreachable(),
        public_abi::VmError::out_of().storage(),
        public_abi::VmError::out_of().memory().val(),
        public_abi::VmError::out_of().memory().wasm_memory(),
        public_abi::VmError::out_of().receipt().nondet_output(),
        public_abi::VmError::out_of().message_fee().total().val(),
        public_abi::VmError::fee().below_minimum(),
        public_abi::VmError::fee().descendant_grant().budget(),
        public_abi::VmError::fee().descendant_grant().tree(),
        public_abi::VmError::fee().descendant_grant().external(),
        public_abi::VmError::evm().reverted(),
        public_abi::VmError::invalid_contract().val(),
        public_abi::VmError::invalid_contract().wasm().linking(),
        public_abi::VmError::exit_code().val_i32(3),
    ];

    for code in codes {
        assert!(
            public_abi::VmError::is_valid_(&code.0),
            "generated code {:?} must pass its own trie check",
            code.0
        );

        let data = leader_bytes(public_abi::ResultCode::VmError, code.0.as_bytes());
        assert!(
            parse_leader_result(&data).is_ok(),
            "generated code {:?} should be proposable",
            code.0
        );
    }
}

// ---------------------------------------------------------------------------
// Publishing the leader's own result.
// ---------------------------------------------------------------------------

#[test]
fn leader_own_error_loses_only_its_detail() {
    assert_eq!(
        strip_vm_error_detail("timeout # took too long").0,
        "timeout"
    );
    assert_eq!(strip_vm_error_detail("timeout").0, "timeout");
    // Only the first separator splits: a detail may itself contain " # ".
    assert_eq!(
        strip_vm_error_detail("exit_code 1 # a # b").0,
        "exit_code 1"
    );
}

#[test]
fn leader_own_error_is_not_self_filtered() {
    // The acceptance check must not run on the leader's own output: rewriting an
    // honest result into a derived-namespace code would guarantee a hash mismatch
    // against honest validators, which unconditionally replace it again.
    let stripped = strip_vm_error_detail("leader_fault nondet_output absent # inner");
    assert_eq!(stripped.0, "leader_fault nondet_output absent");
    assert!(
        parse_leader_result(&leader_bytes(
            public_abi::ResultCode::VmError,
            stripped.0.as_bytes()
        ))
        .is_err(),
        "sanity: acceptance would have rewritten this code, the publish path must not"
    );
}

#[test]
fn stripped_proposable_leader_errors_round_trip_through_acceptance() {
    // The invariant the publish path relies on: an honest leader's published
    // bytes are exactly what an honest validator accepts. Derived errors and
    // fatal timeouts cannot be published by an honest leader.
    for code in [
        "forbidden",
        "wasm_trap unreachable",
        "out_of memory wasm_memory",
        "exit_code 0",
        "exit_code -7",
        "invalid_contract wasm linking",
    ] {
        let published = strip_vm_error_detail(&format!("{code} # some detail"));
        let data = leader_bytes(public_abi::ResultCode::VmError, published.0.as_bytes());

        let accepted = parse_leader_result(&data)
            .unwrap_or_else(|e| panic!("honest leader code {code:?} rejected as {e:?}"));
        assert_eq!(accepted.encode().into_bytes().as_ref(), data);
    }
}

fn runner_hash(byte: u8) -> String {
    Bytes32Hash::from_bytes([byte; 32]).to_gvm32()
}

const LINE_FORK: &str = "genvm/executor/v0.4";
const GATED_FORK: &str = "genvm/executor/v0.4/runners-test";

async fn resolve_gated(active: &str, hash: &str) -> anyhow::Result<crate::runners::Id> {
    let (gated, open) = (runner_hash(1), runner_hash(2));
    let test = EmissionTestContext::with_registry(
        &format!(
            r#"{{"py-genlayer": {{"latest": "{open}", "versions": {{
                "{gated}": {{"forks": "{GATED_FORK}", "supersedes": "{open}"}},
                "{open}": {{"forks": "{LINE_FORK}"}}
            }}}}}}"#
        ),
        active,
    );
    let data = &test.context.data;
    let got = rt::supervisor::actions::resolve_runner_id(
        &data.supervisor,
        &test.context.limiter,
        &data.conf.execution.topmost_runner_id,
        &format!("py-genlayer:{hash}"),
    )
    .await;
    test.shutdown().await;
    got
}

/// The VM code and the full message, which tells the two failure paths apart.
fn vm_failure(error: anyhow::Error) -> (String, String) {
    let message = format!("{error:#}");
    match error.downcast::<rt::errors::Error>().unwrap().kind {
        rt::errors::ErrorKind::Vm(code) => (code.0.into_owned(), message),
        other => panic!("expected a VM error, got {other:?}"),
    }
}

#[tokio::test]
async fn gated_runner_fails_like_an_uninstalled_one_while_its_fork_is_inactive() {
    let malformed = public_abi::VmError::invalid_contract()
        .runner()
        .malformed()
        .0;

    let (gated, gated_message) =
        vm_failure(resolve_gated(LINE_FORK, &runner_hash(1)).await.unwrap_err());
    let (unlisted, unlisted_message) =
        vm_failure(resolve_gated(LINE_FORK, &runner_hash(3)).await.unwrap_err());
    assert_eq!(gated, malformed);
    assert_eq!(gated, unlisted);
    assert!(
        gated_message.contains("is not available on this network"),
        "{gated_message}"
    );
    assert!(
        unlisted_message.contains("is not installed"),
        "{unlisted_message}"
    );

    resolve_gated(&format!("{LINE_FORK},{GATED_FORK}"), &runner_hash(1))
        .await
        .expect("a gated runner resolves once its fork is active");
    resolve_gated(LINE_FORK, &runner_hash(2))
        .await
        .expect("a runner of an active line resolves");
    vm_failure(
        resolve_gated(GATED_FORK, &runner_hash(2))
            .await
            .unwrap_err(),
    );
}

// ---------------------------------------------------------------------------
// Runner init: error classification
// ---------------------------------------------------------------------------

const INIT_RUNNER: &str = "base";
const INIT_DEPENDENCY: &str = "dep";

/// Imports a function nothing provides
///
/// ```wat
/// (module (import "nope" "nope" (func)))
/// ```
const WASM_UNKNOWN_IMPORT: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00, 0x02, 0x0d,
    0x01, 0x04, b'n', b'o', b'p', b'e', 0x04, b'n', b'o', b'p', b'e', 0x00, 0x00,
];

/// Its start function is `unreachable`
///
/// ```wat
/// (module (func unreachable) (start 0))
/// ```
const WASM_START_TRAPS: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00, 0x03, 0x02,
    0x01, 0x00, 0x08, 0x01, 0x00, 0x0a, 0x05, 0x01, 0x03, 0x00, 0x00, 0x0b,
];

/// Starts with 1024 pages of memory
///
/// ```wat
/// (module (memory 1024))
/// ```
const WASM_LARGE_MEMORY: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x05, 0x04, 0x01, 0x00, 0x80, 0x08,
];

/// `(module)`
const WASM_UNNAMED: &[u8] = &[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

/// Its start function returns via `proc_exit(0)`
///
/// ```wat
/// (module
///   (import "wasi_snapshot_preview1" "proc_exit" (func (param i32)))
///   (memory (export "memory") 1)
///   (func (call 0 (i32.const 0)))
///   (start 1))
/// ```
const WASM_START_RETURNS: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x60, 0x01, 0x7f, 0x00, 0x60,
    0x00, 0x00, 0x02, 0x24, 0x01, 0x16, b'w', b'a', b's', b'i', b'_', b's', b'n', b'a', b'p', b's',
    b'h', b'o', b't', b'_', b'p', b'r', b'e', b'v', b'i', b'e', b'w', b'1', 0x09, b'p', b'r', b'o',
    b'c', b'_', b'e', b'x', b'i', b't', 0x00, 0x00, 0x03, 0x02, 0x01, 0x01, 0x05, 0x03, 0x01, 0x00,
    0x01, 0x07, 0x0a, 0x01, 0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00, 0x08, 0x01, 0x01,
    0x0a, 0x08, 0x01, 0x06, 0x00, 0x41, 0x00, 0x10, 0x00, 0x0b,
];

/// Named `m`, its `_initialize` returns via `proc_exit(0)`
///
/// ```wat
/// (module $m
///   (import "wasi_snapshot_preview1" "proc_exit" (func (param i32)))
///   (memory (export "memory") 1)
///   (func (export "_initialize") (call 0 (i32.const 0))))
/// ```
const WASM_INITIALIZE_RETURNS: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x60, 0x01, 0x7f, 0x00, 0x60,
    0x00, 0x00, 0x02, 0x24, 0x01, 0x16, b'w', b'a', b's', b'i', b'_', b's', b'n', b'a', b'p', b's',
    b'h', b'o', b't', b'_', b'p', b'r', b'e', b'v', b'i', b'e', b'w', b'1', 0x09, b'p', b'r', b'o',
    b'c', b'_', b'e', b'x', b'i', b't', 0x00, 0x00, 0x03, 0x02, 0x01, 0x01, 0x05, 0x03, 0x01, 0x00,
    0x01, 0x07, 0x18, 0x02, 0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00, 0x0b, b'_', b'i',
    b'n', b'i', b't', b'i', b'a', b'l', b'i', b'z', b'e', 0x00, 0x01, 0x0a, 0x08, 0x01, 0x06, 0x00,
    0x41, 0x00, 0x10, 0x00, 0x0b, 0x00, 0x09, 0x04, b'n', b'a', b'm', b'e', 0x00, 0x02, 0x01, b'm',
];

/// Named `m`, exports an empty function `f`
///
/// ```wat
/// (module $m (func (export "f")))
/// ```
const WASM_NAMED: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00, 0x03, 0x02,
    0x01, 0x00, 0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x00, 0x0a, 0x04, 0x01, 0x02, 0x00, 0x0b, 0x00,
    0x09, 0x04, b'n', b'a', b'm', b'e', 0x00, 0x02, 0x01, b'm',
];

/// [`WASM_UNKNOWN_IMPORT`] named `m`
///
/// ```wat
/// (module $m (import "nope" "nope" (func)))
/// ```
const WASM_NAMED_UNKNOWN_IMPORT: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00, 0x02, 0x0d,
    0x01, 0x04, b'n', b'o', b'p', b'e', 0x04, b'n', b'o', b'p', b'e', 0x00, 0x00, 0x00, 0x09, 0x04,
    b'n', b'a', b'm', b'e', 0x00, 0x02, 0x01, b'm',
];

/// Named `m`, its `_initialize` returns via `proc_exit(0)` unless it sees exactly 1 argument and 1 environment variable
///
/// ```wat
/// (module
///   (import "wasi_snapshot_preview1" "args_sizes_get" (func (param i32 i32) (result i32))) ;; 0 args
///   (import "wasi_snapshot_preview1" "environ_sizes_get" (func (param i32 i32) (result i32))) ;; 1 env
///   (import "wasi_snapshot_preview1" "proc_exit" (func (param i32))) ;; 2 exit
///   (memory (export "memory") 1)
///   (func (export "_initialize") ;; 3 check
///     (drop (call 0 (i32.const 0) (i32.const 4)))
///     (drop (call 1 (i32.const 8) (i32.const 12)))
///     (if (i32.or
///           (i32.ne (i32.load (i32.const 0)) (i32.const 1))
///           (i32.ne (i32.load (i32.const 8)) (i32.const 1)))
///       (then (call 2 (i32.const 0)))))
///   ;; module `m`, the function names above, empty local names
///   (@custom "name" "\00\02\01m\01\19\04\00\04args\01\03env\02\04exit\03\05check\02\09\04\00\00\01\00\02\00\03\00"))
/// ```
const WASM_INITIALIZE_EXPECTS_1_ARG_1_ENV: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0e, 0x03, 0x60, 0x02, 0x7f, 0x7f, 0x01,
    0x7f, 0x60, 0x01, 0x7f, 0x00, 0x60, 0x00, 0x00, 0x02, 0x77, 0x03, 0x16, 0x77, 0x61, 0x73, 0x69,
    0x5f, 0x73, 0x6e, 0x61, 0x70, 0x73, 0x68, 0x6f, 0x74, 0x5f, 0x70, 0x72, 0x65, 0x76, 0x69, 0x65,
    0x77, 0x31, 0x0e, 0x61, 0x72, 0x67, 0x73, 0x5f, 0x73, 0x69, 0x7a, 0x65, 0x73, 0x5f, 0x67, 0x65,
    0x74, 0x00, 0x00, 0x16, 0x77, 0x61, 0x73, 0x69, 0x5f, 0x73, 0x6e, 0x61, 0x70, 0x73, 0x68, 0x6f,
    0x74, 0x5f, 0x70, 0x72, 0x65, 0x76, 0x69, 0x65, 0x77, 0x31, 0x11, 0x65, 0x6e, 0x76, 0x69, 0x72,
    0x6f, 0x6e, 0x5f, 0x73, 0x69, 0x7a, 0x65, 0x73, 0x5f, 0x67, 0x65, 0x74, 0x00, 0x00, 0x16, 0x77,
    0x61, 0x73, 0x69, 0x5f, 0x73, 0x6e, 0x61, 0x70, 0x73, 0x68, 0x6f, 0x74, 0x5f, 0x70, 0x72, 0x65,
    0x76, 0x69, 0x65, 0x77, 0x31, 0x09, 0x70, 0x72, 0x6f, 0x63, 0x5f, 0x65, 0x78, 0x69, 0x74, 0x00,
    0x01, 0x03, 0x02, 0x01, 0x02, 0x05, 0x03, 0x01, 0x00, 0x01, 0x07, 0x18, 0x02, 0x06, 0x6d, 0x65,
    0x6d, 0x6f, 0x72, 0x79, 0x02, 0x00, 0x0b, 0x5f, 0x69, 0x6e, 0x69, 0x74, 0x69, 0x61, 0x6c, 0x69,
    0x7a, 0x65, 0x00, 0x03, 0x0a, 0x2a, 0x01, 0x28, 0x00, 0x41, 0x00, 0x41, 0x04, 0x10, 0x00, 0x1a,
    0x41, 0x08, 0x41, 0x0c, 0x10, 0x01, 0x1a, 0x41, 0x00, 0x28, 0x02, 0x00, 0x41, 0x01, 0x47, 0x41,
    0x08, 0x28, 0x02, 0x00, 0x41, 0x01, 0x47, 0x72, 0x04, 0x40, 0x41, 0x00, 0x10, 0x02, 0x0b, 0x0b,
    0x00, 0x2f, 0x04, 0x6e, 0x61, 0x6d, 0x65, 0x00, 0x02, 0x01, 0x6d, 0x01, 0x19, 0x04, 0x00, 0x04,
    0x61, 0x72, 0x67, 0x73, 0x01, 0x03, 0x65, 0x6e, 0x76, 0x02, 0x04, 0x65, 0x78, 0x69, 0x74, 0x03,
    0x05, 0x63, 0x68, 0x65, 0x63, 0x6b, 0x02, 0x09, 0x04, 0x00, 0x00, 0x01, 0x00, 0x02, 0x00, 0x03,
    0x00,
];

/// Its start function returns via `proc_exit(0)` if it sees other than 2 arguments and 2 environment variables, and is `unreachable` otherwise
///
/// ```wat
/// (module
///   (import "wasi_snapshot_preview1" "args_sizes_get" (func (param i32 i32) (result i32))) ;; 0 args
///   (import "wasi_snapshot_preview1" "environ_sizes_get" (func (param i32 i32) (result i32))) ;; 1 env
///   (import "wasi_snapshot_preview1" "proc_exit" (func (param i32))) ;; 2 exit
///   (memory (export "memory") 1)
///   (func ;; 3 check
///     (drop (call 0 (i32.const 0) (i32.const 4)))
///     (drop (call 1 (i32.const 8) (i32.const 12)))
///     (if (i32.or
///           (i32.ne (i32.load (i32.const 0)) (i32.const 2))
///           (i32.ne (i32.load (i32.const 8)) (i32.const 2)))
///       (then (call 2 (i32.const 0))))
///     unreachable)
///   (start 3)
///   ;; module `m`, the function names above, empty local names
///   (@custom "name" "\00\02\01m\01\19\04\00\04args\01\03env\02\04exit\03\05check\02\09\04\00\00\01\00\02\00\03\00"))
/// ```
const WASM_START_EXPECTS_2_ARGS_2_ENV: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0e, 0x03, 0x60, 0x02, 0x7f, 0x7f, 0x01,
    0x7f, 0x60, 0x01, 0x7f, 0x00, 0x60, 0x00, 0x00, 0x02, 0x77, 0x03, 0x16, 0x77, 0x61, 0x73, 0x69,
    0x5f, 0x73, 0x6e, 0x61, 0x70, 0x73, 0x68, 0x6f, 0x74, 0x5f, 0x70, 0x72, 0x65, 0x76, 0x69, 0x65,
    0x77, 0x31, 0x0e, 0x61, 0x72, 0x67, 0x73, 0x5f, 0x73, 0x69, 0x7a, 0x65, 0x73, 0x5f, 0x67, 0x65,
    0x74, 0x00, 0x00, 0x16, 0x77, 0x61, 0x73, 0x69, 0x5f, 0x73, 0x6e, 0x61, 0x70, 0x73, 0x68, 0x6f,
    0x74, 0x5f, 0x70, 0x72, 0x65, 0x76, 0x69, 0x65, 0x77, 0x31, 0x11, 0x65, 0x6e, 0x76, 0x69, 0x72,
    0x6f, 0x6e, 0x5f, 0x73, 0x69, 0x7a, 0x65, 0x73, 0x5f, 0x67, 0x65, 0x74, 0x00, 0x00, 0x16, 0x77,
    0x61, 0x73, 0x69, 0x5f, 0x73, 0x6e, 0x61, 0x70, 0x73, 0x68, 0x6f, 0x74, 0x5f, 0x70, 0x72, 0x65,
    0x76, 0x69, 0x65, 0x77, 0x31, 0x09, 0x70, 0x72, 0x6f, 0x63, 0x5f, 0x65, 0x78, 0x69, 0x74, 0x00,
    0x01, 0x03, 0x02, 0x01, 0x02, 0x05, 0x03, 0x01, 0x00, 0x01, 0x07, 0x0a, 0x01, 0x06, 0x6d, 0x65,
    0x6d, 0x6f, 0x72, 0x79, 0x02, 0x00, 0x08, 0x01, 0x03, 0x0a, 0x2b, 0x01, 0x29, 0x00, 0x41, 0x00,
    0x41, 0x04, 0x10, 0x00, 0x1a, 0x41, 0x08, 0x41, 0x0c, 0x10, 0x01, 0x1a, 0x41, 0x00, 0x28, 0x02,
    0x00, 0x41, 0x02, 0x47, 0x41, 0x08, 0x28, 0x02, 0x00, 0x41, 0x02, 0x47, 0x72, 0x04, 0x40, 0x41,
    0x00, 0x10, 0x02, 0x0b, 0x00, 0x0b, 0x00, 0x2f, 0x04, 0x6e, 0x61, 0x6d, 0x65, 0x00, 0x02, 0x01,
    0x6d, 0x01, 0x19, 0x04, 0x00, 0x04, 0x61, 0x72, 0x67, 0x73, 0x01, 0x03, 0x65, 0x6e, 0x76, 0x02,
    0x04, 0x65, 0x78, 0x69, 0x74, 0x03, 0x05, 0x63, 0x68, 0x65, 0x63, 0x6b, 0x02, 0x09, 0x04, 0x00,
    0x00, 0x01, 0x00, 0x02, 0x00, 0x03, 0x00,
];

/// Named `m`, its `_initialize` returns via `proc_exit(0)` unless `gl_call` fails with `forbidden` and `storage_read` succeeds
///
/// ```wat
/// (module
///   (import "genlayer_sdk" "gl_call" (func (param i32 i32 i32) (result i32))) ;; 0 gl
///   (import "genlayer_sdk" "storage_read" (func (param i32 i32 i32 i32) (result i32))) ;; 1 sr
///   (import "wasi_snapshot_preview1" "proc_exit" (func (param i32))) ;; 2 exit
///   (memory (export "memory") 1)
///   (func (export "_initialize") ;; 3 init
///     (if (i32.ne (call 0 (i32.const 0) (i32.const 0) (i32.const 64)) (i32.const 6))
///       (then (call 2 (i32.const 0))))
///     (if (i32.ne
///           (call 1 (i32.const 128) (i32.const 0) (i32.const 192) (i32.const 1))
///           (i32.const 0))
///       (then (call 2 (i32.const 0)))))
///   ;; module `m`, the function names above, empty local names
///   (@custom "name" "\00\02\01m\01\15\04\00\02gl\01\02sr\02\04exit\03\04init\02\09\04\00\00\01\00\02\00\03\00"))
/// ```
const WASM_INITIALIZE_EXPECTS_GL_CALL_FORBIDDEN: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x17, 0x04, 0x60, 0x03, 0x7f, 0x7f, 0x7f,
    0x01, 0x7f, 0x60, 0x04, 0x7f, 0x7f, 0x7f, 0x7f, 0x01, 0x7f, 0x60, 0x01, 0x7f, 0x00, 0x60, 0x00,
    0x00, 0x02, 0x57, 0x03, 0x0c, 0x67, 0x65, 0x6e, 0x6c, 0x61, 0x79, 0x65, 0x72, 0x5f, 0x73, 0x64,
    0x6b, 0x07, 0x67, 0x6c, 0x5f, 0x63, 0x61, 0x6c, 0x6c, 0x00, 0x00, 0x0c, 0x67, 0x65, 0x6e, 0x6c,
    0x61, 0x79, 0x65, 0x72, 0x5f, 0x73, 0x64, 0x6b, 0x0c, 0x73, 0x74, 0x6f, 0x72, 0x61, 0x67, 0x65,
    0x5f, 0x72, 0x65, 0x61, 0x64, 0x00, 0x01, 0x16, 0x77, 0x61, 0x73, 0x69, 0x5f, 0x73, 0x6e, 0x61,
    0x70, 0x73, 0x68, 0x6f, 0x74, 0x5f, 0x70, 0x72, 0x65, 0x76, 0x69, 0x65, 0x77, 0x31, 0x09, 0x70,
    0x72, 0x6f, 0x63, 0x5f, 0x65, 0x78, 0x69, 0x74, 0x00, 0x02, 0x03, 0x02, 0x01, 0x03, 0x05, 0x03,
    0x01, 0x00, 0x01, 0x07, 0x18, 0x02, 0x06, 0x6d, 0x65, 0x6d, 0x6f, 0x72, 0x79, 0x02, 0x00, 0x0b,
    0x5f, 0x69, 0x6e, 0x69, 0x74, 0x69, 0x61, 0x6c, 0x69, 0x7a, 0x65, 0x00, 0x03, 0x0a, 0x2d, 0x01,
    0x2b, 0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0xc0, 0x00, 0x10, 0x00, 0x41, 0x06, 0x47, 0x04, 0x40,
    0x41, 0x00, 0x10, 0x02, 0x0b, 0x41, 0x80, 0x01, 0x41, 0x00, 0x41, 0xc0, 0x01, 0x41, 0x01, 0x10,
    0x01, 0x41, 0x00, 0x47, 0x04, 0x40, 0x41, 0x00, 0x10, 0x02, 0x0b, 0x0b, 0x00, 0x2b, 0x04, 0x6e,
    0x61, 0x6d, 0x65, 0x00, 0x02, 0x01, 0x6d, 0x01, 0x15, 0x04, 0x00, 0x02, 0x67, 0x6c, 0x01, 0x02,
    0x73, 0x72, 0x02, 0x04, 0x65, 0x78, 0x69, 0x74, 0x03, 0x04, 0x69, 0x6e, 0x69, 0x74, 0x02, 0x09,
    0x04, 0x00, 0x00, 0x01, 0x00, 0x02, 0x00, 0x03, 0x00,
];

/// [`WASM_INITIALIZE_EXPECTS_GL_CALL_FORBIDDEN`] with the probe as its start function
const WAT_START_EXPECTS_GL_CALL_FORBIDDEN: &str = r#"
(module $m
  (import "genlayer_sdk" "gl_call" (func $gl (param i32 i32 i32) (result i32)))
  (import "genlayer_sdk" "storage_read" (func $sr (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
  (memory (export "memory") 1)
  (func $init
    (if (i32.ne (call $gl (i32.const 0) (i32.const 0) (i32.const 64)) (i32.const 6))
      (then (call $exit (i32.const 0))))
    (if (i32.ne
          (call $sr (i32.const 128) (i32.const 0) (i32.const 192) (i32.const 1))
          (i32.const 0))
      (then (call $exit (i32.const 0)))))
  (start $init))
"#;

fn runner_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = genvm_stored_zip::Writer::new();
    for (name, contents) in entries {
        writer
            .add(name, genvm_stored_zip::STORED, contents)
            .unwrap();
    }
    writer.finish().unwrap()
}

fn runner_archive_path(root: &std::path::Path, name: &str, hash: &str) -> std::path::PathBuf {
    let mut path = root.join("runners");
    crate::runners::append_runner_subpath(name, hash, &mut path);
    path.set_extension("zip");
    path
}

/// Runs the init actions of the installed runner `base` holding `entries`;
/// `dep` is installed too, and `install_dep` lays down its archive file
async fn init_outcome(
    entries: &[(&str, &[u8])],
    install_dep: impl FnOnce(&std::path::Path),
) -> anyhow::Result<rt::vm::RunOk> {
    init_outcome_within(u32::MAX, entries, install_dep).await
}

async fn init_outcome_within(
    memory_limit: u32,
    entries: &[(&str, &[u8])],
    install_dep: impl FnOnce(&std::path::Path),
) -> anyhow::Result<rt::vm::RunOk> {
    run_init(memory_limit, entries, install_dep, false).await
}

/// Like [`init_outcome`], but `entries` are the code of the contract being
/// deployed rather than an installed runner, so its wasm is user wasm
async fn init_deployed_outcome(entries: &[(&str, &[u8])]) -> anyhow::Result<rt::vm::RunOk> {
    run_init(u32::MAX, entries, |_| {}, true).await
}

async fn run_init(
    memory_limit: u32,
    entries: &[(&str, &[u8])],
    install_dep: impl FnOnce(&std::path::Path),
    deployed: bool,
) -> anyhow::Result<rt::vm::RunOk> {
    let (base, dep) = (runner_hash(1), runner_hash(2));
    let mut test = EmissionTestContext::build(
        memory_limit,
        100,
        emission_fees(),
        U256::MAX,
        &format!(
            r#"{{
                "{INIT_RUNNER}": {{"latest": "{base}", "versions": {{"{base}": {{"forks": "{LINE_FORK}"}}}}}},
                "{INIT_DEPENDENCY}": {{"latest": "{dep}", "versions": {{"{dep}": {{"forks": "{LINE_FORK}"}}}}}}
            }}"#
        ),
        crate::runners::cache::parse_forks(LINE_FORK, ',').unwrap(),
    );

    let base_path = runner_archive_path(&test._root, INIT_RUNNER, &base);
    std::fs::create_dir_all(base_path.parent().unwrap()).unwrap();
    std::fs::write(&base_path, runner_zip(entries)).unwrap();
    let dep_path = runner_archive_path(&test._root, INIT_DEPENDENCY, &dep);
    std::fs::create_dir_all(dep_path.parent().unwrap()).unwrap();
    install_dep(&dep_path);

    let mut deploy_pin = None;
    test.context.data.conf.execution.topmost_runner_id = if deployed {
        let archive =
            crate::runners::Archive::from_zip_bytes(runner_zip(entries).into(), u32::MAX).unwrap();
        deploy_pin = Some(test.context.data.supervisor.prepopulate_deploy_runner(
            calldata::Address::zero(),
            crate::SlotID::ZERO,
            archive,
        ));
        crate::runners::Id::Chain {
            address: calldata::Address::zero(),
            on: crate::runners::ChainState::Deploy,
            slot: crate::SlotID::ZERO,
        }
    } else {
        crate::runners::Id::Builtin {
            name: symbol_table::GlobalSymbol::new(INIT_RUNNER),
            hash: Bytes32Hash::from_gvm32(&base).unwrap(),
        }
    };
    // a whole root page, so writing it does not read the host
    let mut root_page = [0u8; 32];
    root_page[0] = genvm_common::version::CURRENT
        .major
        .into_int_downcast_panicking();
    test.context
        .data
        .storage
        .write(crate::SlotID::ZERO, 0, &root_page)
        .await
        .unwrap();

    let EmissionTestContext {
        _host_peer,
        _root,
        context,
        ..
    } = test;
    let supervisor = context.data.supervisor.clone();
    // the run future is too large for a test thread stack in debug builds
    let res = Box::pin(rt::spawn_apply_run(&supervisor, Box::new(context.data))).await;
    rt::supervisor::await_nondet_vms(&supervisor).await.unwrap();
    // the supervisor's teardown asserts that no archive is pinned
    drop(deploy_pin);
    res.map(|r| r.run_ok)
}

const LINK_LIB_THEN_START: &[u8] =
    br#"{"Seq": [{"LinkWasm": "lib.wasm"}, {"StartWasm": "main.wasm"}]}"#;

fn depends_on_dependency() -> String {
    format!(r#"{{"Depends": "{INIT_DEPENDENCY}:{}"}}"#, runner_hash(2))
}

#[tokio::test]
async fn init_dependency_loads_before_earlier_link_wasm_runs() {
    let runner_json = format!(
        r#"{{"Seq": [{{"LinkWasm": "lib.wasm"}}, {}, {{"StartWasm": "main.wasm"}}]}}"#,
        depends_on_dependency()
    );
    let res = init_outcome(
        &[
            ("runner.json", runner_json.as_bytes()),
            ("lib.wasm", WASM_INITIALIZE_RETURNS),
        ],
        |_| {},
    )
    .await;
    assert_internal(res, "not found");
}

#[tokio::test]
async fn init_wasm_sees_args_and_env_set_before_it() {
    let res = init_outcome(
        &[
            (
                "runner.json",
                br#"{"Seq": [
                    {"SetArgs": ["a"]},
                    {"AddEnv": {"name": "A", "val": "1"}},
                    {"LinkWasm": "lib.wasm"},
                    {"SetArgs": ["b"]},
                    {"AddEnv": {"name": "B", "val": "2"}},
                    {"StartWasm": "main.wasm"}
                ]}"#,
            ),
            ("lib.wasm", WASM_INITIALIZE_EXPECTS_1_ARG_1_ENV),
            ("main.wasm", WASM_START_EXPECTS_2_ARGS_2_ENV),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(res, public_abi::VmError::wasm_trap().unreachable());
}

#[tokio::test]
async fn init_link_wasm_gl_call_is_forbidden() {
    let res = init_outcome(
        &[
            (
                "runner.json",
                br#"{"Seq": [{"LinkWasm": "lib.wasm"}, {"StartWasm": "main.wasm"}]}"#,
            ),
            ("lib.wasm", WASM_INITIALIZE_EXPECTS_GL_CALL_FORBIDDEN),
            ("main.wasm", WASM_START_TRAPS),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(res, public_abi::VmError::wasm_trap().unreachable());
}

#[tokio::test]
async fn init_link_wasm_start_function_gl_call_is_forbidden() {
    let lib = wat::parse_str(WAT_START_EXPECTS_GL_CALL_FORBIDDEN).unwrap();
    let res = init_outcome(
        &[
            ("runner.json", LINK_LIB_THEN_START),
            ("lib.wasm", &lib),
            ("main.wasm", WASM_START_TRAPS),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(res, public_abi::VmError::wasm_trap().unreachable());
}

#[tokio::test]
async fn init_without_start_wasm_runs_no_link_wasm() {
    let res = init_outcome(
        &[
            ("runner.json", br#"{"LinkWasm": "lib.wasm"}"#),
            ("lib.wasm", WASM_INITIALIZE_RETURNS),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(
        res,
        public_abi::VmError::invalid_contract().runner().malformed(),
    );
}

fn assert_internal(res: anyhow::Result<rt::vm::RunOk>, needle: &str) {
    let err = match res {
        Ok(run_ok) => panic!("expected an internal error, got {run_ok:?}"),
        Err(err) => err,
    };
    let message = format!("{err:#}");
    let err = rt::errors::Error::from(err);
    assert!(
        matches!(err.kind, rt::errors::ErrorKind::Internal),
        "expected an internal error, got {err}"
    );
    assert!(message.contains(needle), "unexpected error: {message}");
}

fn assert_vm_error(res: anyhow::Result<rt::vm::RunOk>, code: public_abi::VmError) {
    match res {
        Ok(rt::vm::RunOk::VMError(actual, cause)) => {
            assert_eq!(actual, code, "cause: {cause:?}")
        }
        Ok(other) => panic!("expected {code:?}, got {other:?}"),
        Err(err) => panic!("expected {code:?}, got {err:#}"),
    }
}

#[tokio::test]
async fn init_dependency_without_archive_is_internal() {
    let runner_json = depends_on_dependency();
    let res = init_outcome(&[("runner.json", runner_json.as_bytes())], |_| {}).await;
    assert_internal(res, "not found");
}

#[tokio::test]
async fn init_dependency_with_unreadable_archive_is_internal() {
    let runner_json = depends_on_dependency();
    let res = init_outcome(&[("runner.json", runner_json.as_bytes())], |path| {
        std::fs::create_dir(path).unwrap();
    })
    .await;
    assert_internal(res, "reading runner archive");
}

#[tokio::test]
async fn init_dependency_with_malformed_archive_is_internal() {
    let runner_json = depends_on_dependency();
    let res = init_outcome(&[("runner.json", runner_json.as_bytes())], |path| {
        std::fs::write(path, b"not a zip").unwrap();
    })
    .await;
    assert_internal(res, "cannot open ZIP archive");
}

fn push_uleb(out: &mut Vec<u8>, mut v: usize) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Valid wasm with a single `br_table` of `targets` targets plus the default
fn wasm_with_br_table(targets: usize) -> Vec<u8> {
    let mut body = vec![0x00, 0x02, 0x40, 0x41, 0x00, 0x0e];
    push_uleb(&mut body, targets);
    body.resize(body.len() + targets + 1, 0x00);
    body.extend_from_slice(&[0x0b, 0x0b]);

    let mut code = vec![0x01];
    push_uleb(&mut code, body.len());
    code.extend_from_slice(&body);

    let mut wasm = vec![
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x02, 0x01, 0x00, 0x0a,
    ];
    push_uleb(&mut wasm, code.len());
    wasm.extend_from_slice(&code);
    wasm
}

#[tokio::test]
async fn init_registry_compile_failure_after_validation_is_internal() {
    // a registry runner skips the user wasm caps, so Cranelift sees the br_table
    let wasm = wasm_with_br_table(70_000);
    let res = init_outcome(
        &[
            ("runner.json", br#"{"StartWasm": "main.wasm"}"#),
            ("main.wasm", &wasm),
        ],
        |_| {},
    )
    .await;
    assert_internal(res, "compiling wasm");
}

#[tokio::test]
async fn init_br_table_past_its_cap_is_wasm_validating() {
    let wasm = wasm_with_br_table(70_000);
    let res = init_deployed_outcome(&[
        ("runner.json", br#"{"StartWasm": "main.wasm"}"#),
        ("main.wasm", &wasm),
    ])
    .await;
    assert_vm_error(
        res,
        public_abi::VmError::invalid_contract().wasm().validating(),
    );
}

#[tokio::test]
async fn init_unknown_import_is_wasm_linking() {
    let res = init_outcome(
        &[
            ("runner.json", br#"{"StartWasm": "main.wasm"}"#),
            ("main.wasm", WASM_UNKNOWN_IMPORT),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(
        res,
        public_abi::VmError::invalid_contract().wasm().linking(),
    );
}

#[tokio::test]
async fn init_start_function_trap_keeps_its_trap_code() {
    let res = init_outcome(
        &[
            ("runner.json", br#"{"StartWasm": "main.wasm"}"#),
            ("main.wasm", WASM_START_TRAPS),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(res, public_abi::VmError::wasm_trap().unreachable());
}

#[tokio::test]
async fn init_link_wasm_unknown_import_is_wasm_linking() {
    let res = init_outcome(
        &[
            ("runner.json", LINK_LIB_THEN_START),
            ("lib.wasm", WASM_NAMED_UNKNOWN_IMPORT),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(
        res,
        public_abi::VmError::invalid_contract().wasm().linking(),
    );
}

#[tokio::test]
async fn init_link_wasm_unnamed_module_is_wasm_linking() {
    let res = init_outcome(
        &[
            ("runner.json", LINK_LIB_THEN_START),
            ("lib.wasm", WASM_UNNAMED),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(
        res,
        public_abi::VmError::invalid_contract().wasm().linking(),
    );
}

#[tokio::test]
async fn init_link_wasm_duplicate_instance_name_is_wasm_linking() {
    let res = init_outcome(
        &[
            (
                "runner.json",
                br#"{"Seq": [{"LinkWasm": "a.wasm"}, {"LinkWasm": "b.wasm"}, {"StartWasm": "main.wasm"}]}"#,
            ),
            ("a.wasm", WASM_NAMED),
            ("b.wasm", WASM_NAMED),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(
        res,
        public_abi::VmError::invalid_contract().wasm().linking(),
    );
}

#[tokio::test]
async fn init_memory_over_budget_is_out_of_memory() {
    let res = init_outcome_within(
        genvm_common::internal_constants::memory_limiter_consts::VM_SPAWN_COST + (32 << 20),
        &[
            ("runner.json", br#"{"StartWasm": "main.wasm"}"#),
            ("main.wasm", WASM_LARGE_MEMORY),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(res, public_abi::VmError::out_of().memory().wasm_memory());
}

#[tokio::test]
async fn init_start_function_return_is_invalid_contract() {
    let res = init_outcome(
        &[
            ("runner.json", br#"{"StartWasm": "main.wasm"}"#),
            ("main.wasm", WASM_START_RETURNS),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(res, public_abi::VmError::invalid_contract().val());
}

#[tokio::test]
async fn init_initialize_return_is_invalid_contract() {
    let res = init_outcome(
        &[
            ("runner.json", LINK_LIB_THEN_START),
            ("lib.wasm", WASM_INITIALIZE_RETURNS),
        ],
        |_| {},
    )
    .await;
    assert_vm_error(res, public_abi::VmError::invalid_contract().val());
}
