__all__ = ('SentenceTransformer', 'SentenceTransformerFromPath')

import collections.abc
import json
import os
import typing
import warnings
from pathlib import Path

import numpy as np
import onnx
from numpy.typing import DTypeLike

from ._nn import get_run_onnx

MODELS_ROOT = Path('/models')
"""
Model runners map their files to ``/models/<name>/``
"""

_LEGACY_INPUTS = ('input_ids', 'attention_mask', 'token_type_ids')

_models = os.getenv('GENLAYER_EMBEDDINGS_MODELS', '')
_models_paths = _models.split(':')

_ALL_MODELS = {}


def _describe(root: Path) -> dict:
	data = json.loads(root.joinpath('model.json').read_text())
	return {**data, 'path': root.joinpath(data.get('model', 'model.onnx')), 'dir': root}


for i in _models_paths:
	if len(i) == 0:
		continue
	desc = _describe(Path(i))
	_ALL_MODELS[desc['name']] = desc


def _find_model(model: str) -> dict:
	"""
	Reads the ``model.json`` description of a model, which may set:

	- ``name``: the model name, equal to its directory name
	- ``model``: the ONNX file, ``model.onnx`` by default
	- ``tokenizer``: a huggingface ``tokenizer.json`` file; without it, the
		BERT uncased WordPiece of ``word_piece_tokenizer``
	- ``inputs``: the ONNX inputs to feed, a subset of ``input_ids``,
		``attention_mask`` and ``token_type_ids``; all 3 by default
	- ``output``: the output holding the embedding, ``embedding`` by default
	- ``pooling``: ``none`` (default) for an already pooled output, or ``mean``
		or ``cls`` over the token axis of ``output``
	- ``normalize``: whether to scale the embedding to unit length, false by default
	- ``prefix``: text prepended to every input, such as an instruction
	- ``tokens_truncate``: the token count cap, special tokens included
	- ``rename-outputs``: ONNX output renames, applied before ``output``

	:raises KeyError: if no such model is mapped
	"""
	if (desc := _ALL_MODELS.get(model)) is not None:
		return desc
	root = MODELS_ROOT.joinpath(model)
	if (
		model in ('', '.', '..') or '/' in model or not root.joinpath('model.json').exists()
	):
		raise KeyError(
			f'embedding model {model!r} is not available; did you add its runner to `Depends`?'
		)
	desc = _describe(root)
	_ALL_MODELS[model] = desc
	return desc


def _model_inputs(desc: dict) -> list[str]:
	names: list[str] = desc.get('inputs', list(_LEGACY_INPUTS))
	if unknown := set(names) - set(_LEGACY_INPUTS):
		raise ValueError(f'unsupported model inputs {sorted(unknown)}')
	return names


def get_model(
	model: str, inputs: dict[str, DTypeLike] | None = None, *, models_db=None
):
	"""
	:param inputs: the ONNX inputs to declare, those of the description by default
	"""
	model_desc = _find_model(model) if models_db is None else models_db[model]
	if inputs is None:
		inputs = {k: np.int64 for k in _model_inputs(model_desc)}
	builder, inp = _build(model_desc, list(inputs))
	return builder.finish(parameters=inp)


def _build(model_desc: dict, inputs: list[str], **builder_args):
	onnx_model = onnx.load_model(model_desc['path'], load_external_data=False)
	rename_outputs = model_desc.get('rename-outputs', {})
	builder, inp = get_run_onnx(
		onnx_model, {k: k for k in inputs}, rename_outputs, extra_builder_args=builder_args
	)
	builder._prelude.append(
		f'tokens_truncate = {repr(model_desc.get("tokens_truncate", None))}\n'
	)
	return builder, inp


def precompile(model_json: Path) -> str:
	"""
	:returns: python source of the model, for :py:func:`SentenceTransformerFromPath`
	"""
	data = json.loads(model_json.read_text())
	desc = {**data, 'path': model_json.parent.joinpath(data.get('model', 'model.onnx'))}
	builder, inp = _build(desc, _model_inputs(desc), compress=True)
	builder._prelude.append(f'model_desc = {repr(data)}\n')
	return builder.finish_str(parameters=inp)


def prod(x: collections.abc.Sequence[int]):
	res = 1
	for i in x:
		res *= i
	return res


def _unfold(x: np.ndarray):
	return x.reshape(prod(x.shape))


_cache_sentence_transformer_by_path: dict[str, typing.Callable[[str], np.ndarray]] = {}
_cache_sentence_transformer_by_model: dict[str, typing.Callable[[str], np.ndarray]] = {}


def _make_tokenizer(desc: dict, root: Path) -> typing.Callable[[str], list[int]]:
	truncate: int | None = desc.get('tokens_truncate', None)
	prefix: str = desc.get('prefix', '')

	if (file := desc.get('tokenizer')) is None:
		from word_piece_tokenizer import WordPieceTokenizer

		legacy = WordPieceTokenizer()

		def tokenize_legacy(text: str) -> list[int]:
			res = legacy.tokenize(prefix + text)
			if truncate and len(res) > truncate:
				warnings.warn(f'truncating input tokens from {len(res)} to {truncate}')
				res = res[:truncate]
			return res

		return tokenize_legacy

	import tokenizer_json

	tok = tokenizer_json.load(str(root.joinpath(file)))
	if truncate is not None and truncate < len(tok.head) + len(tok.tail):
		raise ValueError(f'tokens_truncate {truncate} is shorter than the special tokens')

	def tokenize(text: str) -> list[int]:
		res = tok.tokenize(prefix + text)
		if truncate and len(res) > truncate:
			warnings.warn(f'truncating input tokens from {len(res)} to {truncate}')
			# what tokenize(..., max_length=truncate) gives, without a second pass
			tail = len(tok.tail)
			res = res[: truncate - tail] + res[len(res) - tail :]
		return res

	return tokenize


def _wrap(
	desc: dict, root: Path, make_model: typing.Callable[[], typing.Callable[..., dict]]
) -> typing.Callable[[str], np.ndarray]:
	input_names = _model_inputs(desc)
	output: str = desc.get('output', 'embedding')
	pooling: str = desc.get('pooling', 'none')
	if pooling not in ('none', 'mean', 'cls'):
		raise ValueError(f'unsupported pooling {pooling!r}')
	normalize: bool = desc.get('normalize', False)
	tokenize = _make_tokenizer(desc, root)
	nn_model = make_model()

	def ret(text: str) -> np.ndarray:
		ids = np.array([tokenize(text)], np.int64)
		feeds = {
			'input_ids': ids,
			'attention_mask': np.ones(ids.shape, ids.dtype),
			'token_type_ids': np.zeros(ids.shape, ids.dtype),
		}
		out = nn_model(**{k: feeds[k] for k in input_names})[output]
		if pooling == 'mean':
			out = out[0].mean(axis=0)
		elif pooling == 'cls':
			out = out[0, 0]
		out = _unfold(out)
		if normalize:
			out = out / np.linalg.norm(out)
		return out

	return ret


def SentenceTransformerFromPath(path: str) -> typing.Callable[[str], np.ndarray]:
	"""
	:param path: python source made by :py:func:`precompile`; a ``tokenizer``
		file of its description is looked up next to it
	"""
	if res := _cache_sentence_transformer_by_path.get(path):
		return res
	globs = {}
	exec(Path(path).read_text(), globs)
	desc = globs.get(
		'model_desc', {'tokens_truncate': globs.get('tokens_truncate', None)}
	)
	res = _wrap(desc, Path(path).parent, lambda: globs['main'])
	_cache_sentence_transformer_by_path[path] = res
	return res


def SentenceTransformer(model: str) -> typing.Callable[[str], np.ndarray]:
	"""
	:param model: name of a model whose runner the contract ``Depends`` on
	:returns: a function from text to its 1-dimensional embedding
	"""
	if res := _cache_sentence_transformer_by_model.get(model):
		return res
	desc = _find_model(model)
	res = _wrap(
		desc,
		desc.get('dir', MODELS_ROOT.joinpath(model)),
		lambda: get_model(model, models_db={model: desc}),
	)
	_cache_sentence_transformer_by_model[model] = res
	return res
