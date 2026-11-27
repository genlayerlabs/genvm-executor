import functools
import operator
import typing
from collections.abc import Sequence
from typing import Union

import numpy as np

from . import DTYPE_MAP_STR
from .builder import Builder

Tensor = str  # String-based tensor representation


def get_as_const(x: Tensor) -> np.ndarray:
	raise NotImplementedError('get_as_const not available in codegen system')


def prod[T](x: typing.Iterable[T]) -> Union[T, int]:
	# typeshed cannot match operator.mul's overloads against reduce's signature
	return functools.reduce(operator.mul, x, 1)  # pyright: ignore[reportArgumentType]


def flatten[T](l: typing.Iterable[typing.Iterable[T]]):
	return [item for sublist in l for item in sublist]


def _axes(axes, noop_with_empty_axes) -> Sequence[int] | None:
	if axes is not None:
		return axes
	return [] if noop_with_empty_axes else None


def Abs(builder: Builder, x: Tensor):
	return builder.add_decl(f'np.abs({x})')


def Add(builder: Builder, x: Tensor, other: Tensor, broadcast=None, axis=None):
	return builder.add_decl(f'{x} + {other}')


def Cast(builder: Builder, x: Tensor, to: int, saturate=1):
	typ = DTYPE_MAP_STR[to]
	return builder.add_decl(f'{x}.astype({typ})')


def Concat(builder: Builder, *xs: Tensor, axis):
	tensor_list = f'[{", ".join(xs)}]'
	return builder.add_decl(f'np.concatenate({tensor_list}, axis={axis})')


def Constant(
	builder: Builder,
	value: Tensor | None = None,
	value_float=None,
	value_floats=None,
	value_int=None,
	value_ints=None,
	value_string=None,
	value_strings=None,
):
	if value is not None:
		return value
	np_val: np.ndarray

	if value_float is not None:
		np_val = np.array([value_float], dtype=np.float32)
	elif value_floats is not None:
		np_val = np.array(value_floats, dtype=np.float32)
	elif value_int is not None:
		np_val = np.array([value_int], dtype=np.int64)
	elif value_ints is not None:
		np_val = np.array(value_ints, dtype=np.int64)
	else:
		assert False
	return builder.add_const(np_val)


def ConstantOfShape(builder: Builder, shape: Tensor, value: Tensor | None = None):
	if value is None:
		value = builder.add_const(np.zeros(1, dtype=np.float32))
	return builder.add_decl(f'np.full(tuple({shape}), {value}[0], dtype={value}.dtype)')


def Cos(builder: Builder, x: Tensor):
	return builder.add_decl(f'np.cos({x})')


def DequantizeLinear(
	builder: Builder,
	x: Tensor,
	scale: Tensor,
	zero_point: Tensor | None = None,
	axis=1,
	block_size=0,
):
	if block_size:
		raise Exception('blocked DequantizeLinear is not supported')

	def per_axis(t: Tensor) -> Tensor:
		# a 1-D scale or zero point runs along `axis`
		return builder.add_decl(
			f'{t}.reshape(tuple(-1 if i == {axis} % {x}.ndim else 1 for i in range({x}.ndim))) if {t}.ndim == 1 else {t}'
		)

	if zero_point is not None:
		x = builder.add_decl(
			f'{x}.astype(np.int32) - {per_axis(zero_point)}.astype(np.int32)'
		)
	return builder.add_decl(f'{x}.astype(np.float32) * {per_axis(scale)}')


def DynamicQuantizeLinear(builder: Builder, x: Tensor):
	lo = builder.add_decl(f'min(np.float32(0), {x}.min())')
	hi = builder.add_decl(f'max(np.float32(0), {x}.max())')
	scale = builder.add_decl(f'np.float32(({hi} - {lo}) / np.float32(255))')
	zp = builder.add_decl(
		f'np.uint8(np.clip(np.round(-{lo} / {scale}), 0, 255)) if {scale} != 0 else np.uint8(0)'
	)
	y = builder.add_decl(
		f'np.clip(np.round({x} / {scale}) + {zp}, 0, 255).astype(np.uint8) if {scale} != 0 else np.full({x}.shape, {zp}, np.uint8)'
	)
	return y, scale, zp


def Div(builder: Builder, x: Tensor, other: Tensor):
	return builder.add_decl(f'({x} / {other}).astype({x}.dtype)')


def Equal(builder: Builder, x: Tensor, other: Tensor):
	return builder.add_decl(f'np.equal({x}, {other})')


def Erf(builder: Builder, x: Tensor):
	return builder.add_decl(f'extra_erf({x})')


def Expand(builder: Builder, x: Tensor, shape: Tensor):
	return builder.add_decl(
		f'np.broadcast_to({x}, np.broadcast_shapes({x}.shape, tuple({shape})))'
	)


def Gather(builder: Builder, x: Tensor, indices: Tensor, axis=0):
	return builder.add_decl(f'np.take({x}, {indices}, axis={axis})')


def Gemm(
	builder: Builder,
	A: Tensor,
	B: Tensor,
	C: Tensor | None = None,
	alpha=1.0,
	beta=1.0,
	transA=0,
	transB=0,
	broadcast=0,
):
	if bool(transA):
		A = builder.add_decl(f'{A}.T')
	if bool(transB):
		B = builder.add_decl(f'{B}.T')
	alph = builder.add_const(alpha)
	ret = builder.add_decl(f'({alph} * ({A} @ {B}))')
	if C is not None:
		bet = builder.add_const(beta)
		ret = builder.add_decl(f'({ret} + {bet} * {C})')
	return ret


def LayerNormalization(
	builder: Builder,
	x: Tensor,
	scale: Tensor,
	bias: Tensor | None = None,
	axis=-1,
	epsilon=1e-5,
	stash_type=1,
):
	axes = builder.add_decl(f'tuple(range({axis} % {x}.ndim, {x}.ndim))')
	mean = builder.add_decl(f'{x}.mean(axis={axes}, keepdims=True)')
	centered = builder.add_decl(f'{x} - {mean}')
	var = builder.add_decl(f'({centered} * {centered}).mean(axis={axes}, keepdims=True)')
	inv_std = builder.add_decl(f'np.float32(1) / np.sqrt({var} + np.float32({epsilon}))')
	y = builder.add_decl(f'{centered} * {inv_std} * {scale}')
	if bias is not None:
		y = builder.add_decl(f'{y} + {bias}')
	return y, mean, inv_std


def LessOrEqual(builder: Builder, x: Tensor, other: Tensor):
	return builder.add_decl(f'np.less_equal({x}, {other})')


def MatMul(builder: Builder, x: Tensor, other: Tensor):
	return builder.add_decl(f'{x} @ {other}')


def MatMulInteger(
	builder: Builder,
	a: Tensor,
	b: Tensor,
	a_zero_point: Tensor | None = None,
	b_zero_point: Tensor | None = None,
):
	a = builder.add_decl(f'{a}.astype(np.int32)')
	b = builder.add_decl(f'{b}.astype(np.int32)')
	if a_zero_point is not None:
		# a 1-D zero point of A is per row
		a = builder.add_decl(
			f'{a} - {a_zero_point}.astype(np.int32).reshape((-1, 1) if {a_zero_point}.ndim == 1 else ())'
		)
	if b_zero_point is not None:
		b = builder.add_decl(f'{b} - {b_zero_point}.astype(np.int32)')
	return builder.add_decl(f'{a} @ {b}')


def Max(builder: Builder, *xs: Tensor):
	return builder.add_decl(functools.reduce(lambda a, b: f'np.maximum({a}, {b})', xs))


def Mul(builder: Builder, x: Tensor, other: Tensor):
	return builder.add_decl(f'{x} * {other}')


def Neg(builder: Builder, x: Tensor):
	return builder.add_decl(f'np.negative({x})')


def Not(builder: Builder, x: Tensor):
	return builder.add_decl(f'np.logical_not({x})')


def Pow(builder: Builder, x: Tensor, other: Tensor):
	return builder.add_decl(f'{x} ** {other}')


def Range(builder: Builder, start: Tensor, limit: Tensor, delta: Tensor):
	return builder.add_decl(f'np.arange({start}, {limit}, {delta}, dtype={start}.dtype)')


def ReduceMean(
	builder: Builder, data: Tensor, axes=None, keepdims=1, noop_with_empty_axes=0
):
	axes_processed = _axes(axes, noop_with_empty_axes)
	if axes_processed is None:
		return builder.add_decl(f'{data}.mean(keepdims={bool(keepdims)})')
	else:
		return builder.add_decl(
			f'{data}.mean(axis=tuple({axes_processed}), keepdims={bool(keepdims)})'
		)


def ReduceSum_1(builder: Builder, data: Tensor, axes=None, keepdims=1):
	if axes is None:
		return builder.add_decl(f'{data}.sum(keepdims={bool(keepdims)})')
	return builder.add_decl(f'{data}.sum(axis=tuple({axes}), keepdims={bool(keepdims)})')


def ReduceSum_13(
	builder: Builder,
	data: Tensor,
	axes: Tensor | None = None,
	keepdims=1,
	noop_with_empty_axes=0,
):
	if axes is None:
		if noop_with_empty_axes:
			return data
		return builder.add_decl(f'{data}.sum(keepdims={bool(keepdims)})')
	# an empty axes tensor reduces everything unless noop_with_empty_axes is set
	empty = '()' if noop_with_empty_axes else 'None'
	return builder.add_decl(
		f'{data}.sum(axis=tuple(int(a) for a in {axes}) or {empty}, keepdims={bool(keepdims)})'
	)


ReduceSum = {1: ReduceSum_1, 13: ReduceSum_13}


def Reshape(builder: Builder, data: Tensor, shape: Tensor, allowzero=0):
	return builder.add_decl(f'{data}.reshape({shape})')


def Shape(builder: Builder, data: Tensor, end=None, start=0):
	slice_part = f'{start}:{end}' if end is not None else f'{start}:'
	return builder.add_decl(f'np.array({data}.shape[{slice_part}], dtype=np.int64)')


def Sin(builder: Builder, x: Tensor):
	return builder.add_decl(f'np.sin({x})')


def Softmax_1(builder: Builder, x: Tensor, axis=1):
	x_max = builder.add_decl(f'{x}.max(axis={axis}, keepdims=True)')
	x_shifted = builder.add_decl(f'{x} - {x_max}')
	exp_x = builder.add_decl(f'np.exp({x_shifted})')
	sum_exp = builder.add_decl(f'{exp_x}.sum(axis={axis}, keepdims=True)')
	return builder.add_decl(f'{exp_x} / {sum_exp}')


def Softmax_13(builder: Builder, x: Tensor, axis=-1):
	x_max = builder.add_decl(f'{x}.max(axis={axis}, keepdims=True)')
	x_shifted = builder.add_decl(f'{x} - {x_max}')
	exp_x = builder.add_decl(f'np.exp({x_shifted})')
	sum_exp = builder.add_decl(f'{exp_x}.sum(axis={axis}, keepdims=True)')
	return builder.add_decl(f'{exp_x} / {sum_exp}')


Softmax = {1: Softmax_1, 13: Softmax_13}


def Sqrt(builder: Builder, x: Tensor):
	return builder.add_decl(f'np.sqrt({x})')


def Squeeze(builder: Builder, data: Tensor, axes: Tensor | None = None):
	if axes is None:
		return builder.add_decl(f'np.squeeze({data})')
	return builder.add_decl(f'np.squeeze({data}, axis=tuple(int(a) for a in {axes}))')


def Sub(builder: Builder, x: Tensor, other: Tensor):
	return builder.add_decl(f'{x} - {other}')


def Tanh(builder: Builder, x: Tensor):
	return builder.add_decl(f'np.tanh({x})')


def Transpose(builder: Builder, x: Tensor, perm=None):
	if isinstance(perm, list):
		perm = tuple(perm)
	return builder.add_decl(f'{x}.transpose({perm})')


def Unsqueeze(builder: Builder, data: Tensor, axes):
	return builder.add_decl(f'np.expand_dims({data}, axis=tuple({axes}))')


def Where(builder: Builder, condition: Tensor, x: Tensor, other: Tensor):
	return builder.add_decl(f'np.where({condition}, {x}, {other})')
