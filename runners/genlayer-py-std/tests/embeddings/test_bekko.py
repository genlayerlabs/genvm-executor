import huggingface_hub
import numpy as np
import pytest
import torch
from genlayer_embeddings import model_wrappers
from transformers import AutoModel, AutoTokenizer

from . import root_dir

NAME = 'bekko-embedding-v1-a25m-qint8'
REPO = 'hotchpotch/bekko-embedding-v1-a25m'
REV = '44f0b8af0f487acd0ccf1a7cb7ae7a29a6dfc09c'

TEXTS = [
	'GenLayer runs intelligent contracts.',
	'젠레이어는 지능형 계약을 실행합니다.',
	'人工知能の発展により、多くの産業が変革を迎えています。',
	'The cat sat quietly on the windowsill watching the rain fall outside.',
]


@pytest.fixture(scope='module')
def models_root(tmp_path_factory):
	root = tmp_path_factory.mktemp('models')
	d = root.joinpath(NAME)
	d.mkdir()
	d.joinpath('model.json').symlink_to(
		root_dir.joinpath('runners', 'models', NAME, 'model.json')
	)
	for src, dst in [
		('onnx/model_qint8_avx512_not_recommended.onnx', 'model.onnx'),
		('tokenizer.json', 'tokenizer.json'),
	]:
		d.joinpath(dst).symlink_to(huggingface_hub.hf_hub_download(REPO, src, revision=REV))
	return root


@pytest.fixture(scope='module')
def reference():
	tok = AutoTokenizer.from_pretrained(REPO, revision=REV)
	model = AutoModel.from_pretrained(REPO, revision=REV)

	def run(text: str) -> np.ndarray:
		with torch.no_grad():
			out = model(**tok(text, return_tensors='pt')).last_hidden_state[0].mean(dim=0)
		res = out.numpy()
		return res / np.linalg.norm(res)

	return run


def test_close_to_float_reference(monkeypatch, models_root, reference):
	monkeypatch.setattr(model_wrappers, 'MODELS_ROOT', models_root)
	monkeypatch.setattr(model_wrappers, '_ALL_MODELS', {})
	model_wrappers._cache_sentence_transformer_by_model.clear()
	model = model_wrappers.SentenceTransformer(NAME)

	got = np.stack([model(t) for t in TEXTS])
	exp = np.stack([reference(t) for t in TEXTS])

	assert got.dtype == np.float32
	assert got.shape == (len(TEXTS), 384)
	np.testing.assert_allclose(np.linalg.norm(got, axis=1), 1, rtol=1e-5)
	# dynamic int8 quantization against the float32 weights
	assert (got * exp).sum(axis=1).min() > 0.95
	# and similarity ranking survives it
	assert np.array_equal((got @ got.T).argsort(axis=1), (exp @ exp.T).argsort(axis=1))
