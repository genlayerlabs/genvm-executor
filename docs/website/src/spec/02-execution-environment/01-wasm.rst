WASM Utilization
================

Enabled WASM Features and Proposals
-----------------------------------

#. Core Modules
#. Bulk Memory
#. Sign Extension
#. Mutable Globals
#. Multi Value
#. SIMD
#. Saturating Float to Int Conversions
#. Tail Call
#. Reference Types, with ``funcref`` as the only reference type

No other proposal is accepted: a module
that uses one fails with
:ref:`gvm-def-str-trie-value-vm-error-invalid-contract-wasm-validating`.

:ref:`gvm-def-det-mode` Additional Limitations
----------------------------------------------

An operation on a floating point value is allowed *iff* it moves or copies bits
without interpreting them as numbers. The complete allowed set is:

- ``f32.store``, ``f64.store``
- ``f32.load``, ``f64.load``
- ``f32.const``, ``f64.const``
- ``f32.reinterpret_i32``, ``f64.reinterpret_i64``
- ``i32.reinterpret_f32``, ``i64.reinterpret_f64``
- ``f32x4.splat``, ``f64x2.splat``
- ``f32x4.extract_lane``, ``f64x2.extract_lane``
- ``f32x4.replace_lane``, ``f64x2.replace_lane``

Every other ``f32.*``, ``f64.*``, ``f32x4.*`` and ``f64x2.*`` operation is
considered non-deterministic — this covers arithmetic, ``min``/``max``
(including the relaxed and pseudo-min/max forms), ``sqrt``, rounding,
``abs``/``neg``/``copysign``, comparisons, fused multiply-add, and every
conversion between a float and an integer or between float widths. Reaching one
of them in :ref:`gvm-def-det-mode` traps with
:ref:`gvm-def-str-trie-value-vm-error-wasm-trap-nondet-instruction`; a module
merely containing them is not rejected.

Operations on ``v128`` that do not name a float type (``v128.load``,
``v128.store``, ``v128.const``, ``i8x16.shuffle``, ``v128.bitselect``, the
integer lane operations, …) are not floating point operations and are
unrestricted.

:ref:`gvm-def-non-det-mode` does not have these limitations, allowing all floating point operations.

.. _gvm-def-user-wasm:

Module Limits
-------------

A module that ``LinkWasm`` or ``StartWasm`` takes from a :term:`runner` other
than a shipped packaged runner (see :ref:`gvm-def-runner-availability`), that
is from a ``contract``, ``chain:`` or ``custom:`` runner, is *user WASM*. Every
instantiation of user WASM, whether or not an implementation reuses an earlier
compilation of it, goes through these steps in order:

#. the module is checked against the limits below. A module past any of them,
   one that is not a core module, or one whose sections that the limits measure
   do not parse, fails with
   :ref:`gvm-def-str-trie-value-vm-error-invalid-contract-wasm-validating` and
   is not charged
#. its :ref:`compilation charge <gvm-def-wasm-compile-charge>` is consumed
#. it is validated, failing with the same error, and instantiated

A shipped packaged runner is neither checked nor charged; each one stays within
these limits. The limits are:

- module size in octets: :ref:`gvm-def-consts-value-wasm-limits-module-bytes`
- functions, imported and defined: :ref:`gvm-def-consts-value-wasm-limits-functions`
- octets of a function body, locals included:
  :ref:`gvm-def-consts-value-wasm-limits-function-body-bytes`
- *variables* of a function: :ref:`gvm-def-consts-value-wasm-limits-function-vars`.
  These are its parameters, its declared locals and the parameters of the block
  type of every ``block``, ``loop`` and ``if`` in its body
- a function's variables times its *blocks*, the count of its ``block``,
  ``loop``, ``if`` and ``else`` instructions:
  :ref:`gvm-def-consts-value-wasm-limits-function-ssa-cost`; the sum of these
  over the defined functions:
  :ref:`gvm-def-consts-value-wasm-limits-module-ssa-cost`
- parameters and results of a function type:
  :ref:`gvm-def-consts-value-wasm-limits-type-params` and
  :ref:`gvm-def-consts-value-wasm-limits-type-results`. A multi-value block
  type names a function type, so this bounds block types too
- types: :ref:`gvm-def-consts-value-wasm-limits-types`
- labels of a ``br_table``, its default included:
  :ref:`gvm-def-consts-value-wasm-limits-br-table-targets`
- ``block``, ``loop`` and ``if`` instructions open at once within a function:
  :ref:`gvm-def-consts-value-wasm-limits-control-nesting`
- globals, imported and defined: :ref:`gvm-def-consts-value-wasm-limits-globals`
- imports: :ref:`gvm-def-consts-value-wasm-limits-imports`
- exports: :ref:`gvm-def-consts-value-wasm-limits-exports`
- tables, imported and defined: :ref:`gvm-def-consts-value-wasm-limits-tables`
- the initial and the declared maximum size of each table, and the elements of
  all element segments together:
  :ref:`gvm-def-consts-value-wasm-limits-table-elements`
- data segments: :ref:`gvm-def-consts-value-wasm-limits-data-segments`, and
  their octets together: :ref:`gvm-def-consts-value-wasm-limits-data-bytes`
- octets of all custom sections together, names included:
  :ref:`gvm-def-consts-value-wasm-limits-custom-section-bytes`

Memory size is not limited here; memory pages are charged as RAM (see
:ref:`gvm-def-ram-consumption`).

Stack Limiting
--------------

WASM recursion depth is bounded by two counters, each private to a
:term:`sub-VM`, so the depth at which execution traps depends only on the WASM
code and its dynamic call pattern — never on how the code was compiled:

- **call stack**: starts at :ref:`gvm-def-consts-value-top-limits-wasm-call-depth`;
  every active frame costs :math:`1`.
- **value stack**: starts at :ref:`gvm-def-consts-value-top-limits-wasm-stack-value-slots`;
  every active frame costs its function's *value size* — the number of its
  parameters and declared locals plus the maximum operand-stack depth of the
  function body. The value size is derived statically from the function's
  code; every value counts as one slot regardless of its type. The depth
  counts reachable code only: nothing after an instruction that never falls
  through (``unreachable``, ``return``, ``br``, ``br_table``, a tail call, a
  memory access whose static offset and size exceed the memory's declared
  maximum, and in :ref:`gvm-def-det-mode` a forbidden floating point operation)
  counts until the end of a block that a branch targets or, for ``if``, whose
  other arm falls through. The arguments of a plain ``call`` count in both the
  *caller*'s operand-stack depth and the *callee*'s parameters.

The counters change only at frame boundaries:

#. ``call`` (also ``call_indirect``, and the initial host entry into the
   :term:`sub-VM`): on entry the *callee*
   charges both counters — the call stack by :math:`1`, the value stack by its
   value size. If either counter would go below zero, execution traps with
   :ref:`gvm-def-str-trie-value-vm-error-wasm-trap-stack-overflow`. The
   *caller*'s charges remain held for the duration of the call.
#. ``return`` (including falling off the end of the body): the *callee* refunds
   exactly what it charged, immediately before control transfers back to the
   *caller*.
#. ``return_call`` (also ``return_call_indirect``): the *caller* refunds its
   own charges **before** transferring control, then the *callee* charges as
   under ``call`` — a tail-call chain therefore executes at constant depth.
   The tail call's arguments are released by the *caller*'s refund and
   charged again as the *callee*'s parameters.

Calls into host functions charge nothing. Unwinding refunds nothing: whatever
terminates execution early — a trap or a host-initiated exit — makes the
:term:`sub-VM` exit, discarding its counters.

An implementation may keep a native-stack safety backstop, but it must be
sized so that it can never trip before these counters do.

A function whose value size alone, counted as in
:ref:`gvm-def-non-det-mode`, exceeds
:ref:`gvm-def-consts-value-top-limits-wasm-stack-value-slots` makes its module
fail validation in either mode, with
:ref:`gvm-def-str-trie-value-vm-error-invalid-contract-wasm-validating`.

RAM Consumption
---------------

Each WASM table element imposes :ref:`gvm-def-consts-value-memory-limiter-consts-table-entry` :ref:`gvm-def-ram-consumption`\.

Each WASM Memory costs length of bytes it has. A runtime WASM ``memory.grow`` instruction which would exceed the limit returns :math:`-1` and leaves memory unchanged. An instantiation-time reservation that cannot be met is fatal instead; see :ref:`gvm-def-ram-consumption` for the exact error.
