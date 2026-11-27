import json

import numpy as np
import pytest
import word_piece_tokenizer
from genlayer_embeddings import model_wrappers


class _Tokenizer:
	def tokenize(self, text: str) -> list[int]:
		assert text == 'hello'
		return [1, 2, 3]


def test_sentence_transformer_uses_attention_mask(monkeypatch):
	received = {}

	def model(**kwargs):
		received.update(kwargs)
		return {'embedding': np.array([[1.0, 2.0]])}

	monkeypatch.setattr(word_piece_tokenizer, 'WordPieceTokenizer', _Tokenizer)
	monkeypatch.setattr(model_wrappers, 'get_model', lambda *_args, **_kwargs: model)
	monkeypatch.setattr(
		model_wrappers,
		'_ALL_MODELS',
		{'same-key': {}},
	)
	model_wrappers._cache_sentence_transformer_by_model.clear()

	result = model_wrappers.SentenceTransformer('same-key')('hello')

	assert result.tolist() == [1.0, 2.0]
	assert received['attention_mask'].tolist() == [[1, 1, 1]]
	assert received['token_type_ids'].tolist() == [[0, 0, 0]]


def test_model_and_path_caches_do_not_collide(monkeypatch):
	monkeypatch.setattr(word_piece_tokenizer, 'WordPieceTokenizer', _Tokenizer)
	monkeypatch.setattr(
		model_wrappers,
		'get_model',
		lambda *_args, **_kwargs: lambda **_inputs: {'embedding': np.array([[1.0]])},
	)
	monkeypatch.setattr(model_wrappers, '_ALL_MODELS', {'same-key': {}})
	model_wrappers._cache_sentence_transformer_by_model.clear()
	model_wrappers._cache_sentence_transformer_by_path.clear()

	model_wrapper = model_wrappers.SentenceTransformer('same-key')
	monkeypatch.setattr(
		model_wrappers.Path,
		'read_text',
		lambda _self: "def main(**_inputs):\n\treturn {'embedding': None}\n",
	)
	path_wrapper = model_wrappers.SentenceTransformerFromPath('same-key')

	assert model_wrapper is not path_wrapper


_WORDPIECE = {
	'added_tokens': [],
	'normalizer': {
		'type': 'BertNormalizer',
		'clean_text': True,
		'handle_chinese_chars': True,
		'strip_accents': None,
		'lowercase': True,
	},
	'pre_tokenizer': {'type': 'BertPreTokenizer'},
	'post_processor': {
		'type': 'TemplateProcessing',
		'single': [
			{'SpecialToken': {'id': '[CLS]', 'type_id': 0}},
			{'Sequence': {'id': 'A', 'type_id': 0}},
			{'SpecialToken': {'id': '[SEP]', 'type_id': 0}},
		],
		'special_tokens': {
			'[CLS]': {'id': '[CLS]', 'ids': [1], 'tokens': ['[CLS]']},
			'[SEP]': {'id': '[SEP]', 'ids': [2], 'tokens': ['[SEP]']},
		},
	},
	'model': {
		'type': 'WordPiece',
		'unk_token': '[UNK]',
		'continuing_subword_prefix': '##',
		'max_input_chars_per_word': 100,
		'vocab': {'[UNK]': 0, '[CLS]': 1, '[SEP]': 2, 'q': 3, ':': 4, 'a': 5, 'b': 6},
	},
}


def _described(monkeypatch, tmp_path, **desc):
	d = tmp_path.joinpath('m')
	d.mkdir()
	d.joinpath('tokenizer.json').write_text(json.dumps(_WORDPIECE))
	d.joinpath('model.json').write_text(json.dumps({'name': 'm', **desc}))
	monkeypatch.setattr(model_wrappers, 'MODELS_ROOT', tmp_path)
	monkeypatch.setattr(model_wrappers, '_ALL_MODELS', {})
	model_wrappers._cache_sentence_transformer_by_model.clear()
	received = {}

	def model(**kwargs):
		received.update(kwargs)
		ids = kwargs['input_ids'][0].astype(np.float32)
		return {'hidden': np.stack([ids, np.ones_like(ids)], axis=1)[None]}

	def get_model(name, inputs=None, *, models_db):
		assert name == 'm' and inputs is None
		received['declared'] = models_db[name].get('inputs')
		return model

	monkeypatch.setattr(model_wrappers, 'get_model', get_model)
	return received


def test_described_model(monkeypatch, tmp_path):
	received = _described(
		monkeypatch,
		tmp_path,
		tokenizer='tokenizer.json',
		inputs=['input_ids', 'attention_mask'],
		output='hidden',
		pooling='mean',
		normalize=True,
		prefix='q: ',
		tokens_truncate=5,
	)

	with pytest.warns(UserWarning, match='truncating'):
		result = model_wrappers.SentenceTransformer('m')('a b a b')

	# [CLS] q : a [SEP]: the tail special token survives truncation
	assert received['input_ids'].tolist() == [[1, 3, 4, 5, 2]]
	assert received['declared'] == ['input_ids', 'attention_mask']
	assert set(received) == {'declared', 'input_ids', 'attention_mask'}
	exp = np.array([3, 1], np.float32)
	np.testing.assert_allclose(result, exp / np.linalg.norm(exp))


def test_described_model_cls_pooling(monkeypatch, tmp_path):
	_described(
		monkeypatch, tmp_path, tokenizer='tokenizer.json', output='hidden', pooling='cls'
	)
	assert model_wrappers.SentenceTransformer('m')('a').tolist() == [1, 1]


@pytest.mark.parametrize(
	('desc', 'match'),
	[
		({'pooling': 'max'}, 'pooling'),
		({'inputs': ['input_ids', 'position_ids']}, 'position_ids'),
		({'tokenizer': 'tokenizer.json', 'tokens_truncate': 1}, 'special tokens'),
	],
)
def test_described_model_rejected(monkeypatch, tmp_path, desc, match):
	received = _described(monkeypatch, tmp_path, **desc)
	with pytest.raises(ValueError, match=match):
		model_wrappers.SentenceTransformer('m')
	# rejected before loading the model
	assert 'declared' not in received


def test_described_model_missing_output(monkeypatch, tmp_path):
	_described(monkeypatch, tmp_path, tokenizer='tokenizer.json', output='nope')
	with pytest.raises(KeyError, match='nope'):
		model_wrappers.SentenceTransformer('m')('a')


@pytest.mark.parametrize('name', ['missing', '..', 'a/b'])
def test_missing_model(monkeypatch, tmp_path, name):
	monkeypatch.setattr(model_wrappers, 'MODELS_ROOT', tmp_path)
	monkeypatch.setattr(model_wrappers, '_ALL_MODELS', {})
	model_wrappers._cache_sentence_transformer_by_model.clear()
	with pytest.raises(KeyError, match='Depends'):
		model_wrappers.SentenceTransformer(name)
