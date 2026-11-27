import numpy as np
import onnx
import pytest
from genlayer_embeddings import model_wrappers
from genlayer_embeddings._nn import get_run_onnx

_DTYPES = {
	np.float32: 1,
	np.uint8: 2,
	np.int8: 3,
	np.int32: 6,
	np.int64: 7,
	np.bool_: 9,
}


def _tensor(name: str, value: np.ndarray):
	t = onnx.TensorProto()  # pyright: ignore[reportAttributeAccessIssue]
	t.name = name
	t.data_type = _DTYPES[value.dtype.type]
	t.dims.extend(value.shape)
	t.raw_data = value.tobytes()
	return t


def run(
	op: str,
	inputs: dict[str, np.ndarray],
	outputs: list[str],
	*,
	consts: dict[str, np.ndarray] = {},
	opset=17,
	**attrs,
) -> list[np.ndarray]:
	model = onnx.ModelProto()  # pyright: ignore[reportAttributeAccessIssue]
	model.opset_import.add().version = opset
	g = model.graph
	g.name = op
	node = g.node.add()
	node.op_type = op
	node.input.extend([*inputs, *consts])
	node.output.extend(outputs)
	for k, v in attrs.items():
		a = node.attribute.add()
		a.name = k
		if isinstance(v, float):
			a.type, a.f = onnx.AttributeProto.FLOAT, v  # pyright: ignore[reportAttributeAccessIssue]
		elif isinstance(v, int):
			a.type, a.i = onnx.AttributeProto.INT, v  # pyright: ignore[reportAttributeAccessIssue]
		elif isinstance(v, np.ndarray):
			a.type = onnx.AttributeProto.TENSOR  # pyright: ignore[reportAttributeAccessIssue]
			a.t.CopyFrom(_tensor(k, v))
		else:
			a.type = onnx.AttributeProto.INTS  # pyright: ignore[reportAttributeAccessIssue]
			a.ints.extend(v)
	for k in inputs:
		g.input.add().name = k
	for k, v in consts.items():
		g.initializer.append(_tensor(k, v))
	for k in outputs:
		g.output.add().name = k
	builder, params = get_run_onnx(model, {k: k for k in inputs}, {})
	res = builder.finish(parameters=params)(**inputs)
	return [res[k] for k in outputs]


def test_dynamic_quantize_linear():
	# the example from the operator spec
	x = np.array([0, 2, -3, -2.5, 1.34, 0.5], np.float32)
	y, scale, zp = run('DynamicQuantizeLinear', {'x': x}, ['y', 's', 'z'])
	assert y.dtype == np.uint8 and y.tolist() == [153, 255, 0, 26, 221, 179]
	assert np.float32(scale) == np.float32(0.019607844)
	assert int(zp) == 153


def test_dynamic_quantize_linear_constant_zero():
	y, scale, zp = run(
		'DynamicQuantizeLinear', {'x': np.zeros(3, np.float32)}, ['y', 's', 'z']
	)
	assert y.tolist() == [0, 0, 0] and float(scale) == 0 and int(zp) == 0


def test_matmul_integer():
	# the example from the operator spec
	a = np.array([[11, 7, 3], [10, 6, 2], [9, 5, 1], [8, 4, 0]], np.uint8)
	b = np.array([[1, 4], [2, 5], [3, 6]], np.uint8)
	(y,) = run(
		'MatMulInteger',
		{'a': a, 'b': b},
		['y'],
		consts={'a_zp': np.array(12, np.uint8), 'b_zp': np.array(0, np.uint8)},
	)
	assert y.dtype == np.int32
	assert y.tolist() == [[-38, -83], [-44, -98], [-50, -113], [-56, -128]]


def test_dequantize_linear():
	x = np.array([0, 3, 128, 255], np.uint8)
	(y,) = run(
		'DequantizeLinear',
		{'x': x},
		['y'],
		consts={'s': np.array(2, np.float32), 'zp': np.array(128, np.uint8)},
	)
	assert y.dtype == np.float32 and y.tolist() == [-256, -250, 0, 254]


def test_layer_normalization():
	rng = np.random.default_rng(0)
	x = rng.standard_normal((2, 3, 8)).astype(np.float32)
	scale = rng.standard_normal(8).astype(np.float32)
	bias = rng.standard_normal(8).astype(np.float32)
	(y,) = run('LayerNormalization', {'x': x}, ['y'], consts={'s': scale, 'b': bias})
	mean = x.mean(axis=-1, keepdims=True)
	exp = (x - mean) / np.sqrt(x.var(axis=-1, keepdims=True) + 1e-5) * scale + bias
	np.testing.assert_allclose(y, exp, rtol=1e-5, atol=1e-6)


@pytest.mark.parametrize(
	('axes', 'noop', 'exp'),
	[
		(None, 0, [[21]]),
		(None, 1, [[1, 2, 3], [4, 5, 6]]),
		(np.array([], np.int64), 0, [[21]]),
		(np.array([], np.int64), 1, [[1, 2, 3], [4, 5, 6]]),
		(np.array([-1], np.int64), 0, [[6], [15]]),
	],
)
def test_reduce_sum_13(axes, noop, exp):
	data = np.array([[1, 2, 3], [4, 5, 6]], np.float32)
	consts = {} if axes is None else {'axes': axes}
	(y,) = run('ReduceSum', {'d': data}, ['y'], consts=consts, noop_with_empty_axes=noop)
	assert y.tolist() == exp


def test_reduce_sum_1():
	data = np.array([[1, 2, 3], [4, 5, 6]], np.float32)
	(y,) = run('ReduceSum', {'d': data}, ['y'], opset=11, axes=[0], keepdims=0)
	assert y.tolist() == [5, 7, 9]


def test_shape_ops():
	x = np.array([[1], [2]], np.int64)
	(e,) = run('Expand', {'x': x}, ['y'], consts={'s': np.array([1, 3], np.int64)})
	assert e.tolist() == [[1, 1, 1], [2, 2, 2]]
	(c,) = run(
		'ConstantOfShape',
		{'s': np.array([2, 1], np.int64)},
		['y'],
		value=np.array([7], np.int64),
	)
	assert c.dtype == np.int64 and c.tolist() == [[7], [7]]
	(z,) = run('ConstantOfShape', {'s': np.array([2], np.int64)}, ['y'])
	assert z.dtype == np.float32 and z.tolist() == [0, 0]
	(r,) = run(
		'Range',
		{},
		['y'],
		consts={
			'a': np.array(1, np.int64),
			'b': np.array(8, np.int64),
			'd': np.array(3, np.int64),
		},
	)
	assert r.tolist() == [1, 4, 7]
	(sq,) = run('Squeeze', {'x': x}, ['y'], consts={'a': np.array([1], np.int64)})
	assert sq.tolist() == [1, 2]


def test_elementwise_ops():
	x = np.array([-1.5, 0, 2], np.float32)
	other = np.array([1, 0, -3], np.float32)
	assert run('Abs', {'x': x}, ['y'])[0].tolist() == [1.5, 0, 2]
	assert run('Neg', {'x': x}, ['y'])[0].tolist() == [1.5, 0, -2]
	assert run('Max', {'x': x, 'o': other, 'z': np.zeros(1, np.float32)}, ['y'])[
		0
	].tolist() == [
		1,
		0,
		2,
	]
	eq = run('Equal', {'x': x, 'o': other}, ['y'])[0]
	assert eq.tolist() == [False, True, False]
	assert run('Not', {'x': eq}, ['y'])[0].tolist() == [True, False, True]
	assert run('LessOrEqual', {'x': x, 'o': other}, ['y'])[0].tolist() == [
		True,
		True,
		False,
	]
	assert run('Where', {'c': eq, 'x': x, 'o': other}, ['y'])[0].tolist() == [1, 0, -3]
	np.testing.assert_allclose(run('Cos', {'x': x}, ['y'])[0], np.cos(x))
	np.testing.assert_allclose(run('Sin', {'x': x}, ['y'])[0], np.sin(x))


def test_dequantize_linear_per_axis():
	x = np.array([[0, 10], [20, 30]], np.uint8)
	(y,) = run(
		'DequantizeLinear',
		{'x': x},
		['y'],
		consts={'s': np.array([1, 2], np.float32), 'zp': np.array([0, 10], np.uint8)},
		axis=0,
	)
	assert y.tolist() == [[0, 10], [20, 40]]


def test_matmul_integer_per_row_zero_point():
	a = np.array([[1, 2], [3, 4], [5, 6]], np.uint8)
	b = np.eye(2, dtype=np.uint8)
	(y,) = run(
		'MatMulInteger',
		{'a': a, 'b': b},
		['y'],
		consts={'a_zp': np.array([1, 2, 3], np.uint8)},
	)
	assert y.tolist() == [[0, 1], [1, 2], [2, 3]]


def test_constant_of_empty_shape():
	(c,) = run('ConstantOfShape', {'s': np.array([0, 3], np.int64)}, ['y'])
	assert c.shape == (0, 3)


def test_precompiled_source_matches(tmp_path):
	# an embedding table big enough to be compressed into the source
	table = np.arange(30522 * 2, dtype=np.float32).reshape(30522, 2)
	model = onnx.ModelProto()  # pyright: ignore[reportAttributeAccessIssue]
	model.opset_import.add().version = 17
	node = model.graph.node.add()
	node.op_type = 'Gather'
	node.input.extend(['table', 'input_ids'])
	node.output.append('embedding')
	model.graph.input.add().name = 'input_ids'
	model.graph.initializer.append(_tensor('table', table))
	model.graph.output.add().name = 'embedding'
	tmp_path.joinpath('model.onnx').write_bytes(model.SerializeToString())
	tmp_path.joinpath('model.json').write_text(
		'{"name": "tiny", "inputs": ["input_ids"]}'
	)

	src = model_wrappers.precompile(tmp_path.joinpath('model.json'))
	assert 'zlib.decompress' in src
	tmp_path.joinpath('tiny.py').write_text(src)
	got = model_wrappers.SentenceTransformerFromPath(str(tmp_path.joinpath('tiny.py')))(
		'this is'
	)

	# the legacy tokenizer: [CLS] this is [SEP]
	assert got.tolist() == table[[101, 2023, 2003, 102]].reshape(-1).tolist()
