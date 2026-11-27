import huggingface_hub
import pytest
import tokenizer_json
import tokenizers

REPOS = {
	'bpe': (
		'hotchpotch/bekko-embedding-v1-a25m',
		'44f0b8af0f487acd0ccf1a7cb7ae7a29a6dfc09c',
	),
	'unigram': (
		'intfloat/multilingual-e5-small',
		'614241f622f53c4eeff9890bdc4f31cfecc418b3',
	),
	'wordpiece': (
		'hotchpotch/bekko-static-embedding-v1',
		'c18167b8f244c1bc6de21ce9b710bac8a29c4615',
	),
}

TEXTS = [
	'',
	' ',
	'  leading and  double  spaces ',
	'This is an example sentence. But with Upper Letters!',
	'naïve café, Ångström — “quotes” …',
	'tabs\tand\nnewlines\r\n',
	'Солнце медленно скрывалось за горизонтом.',
	'桜の花が春風に舞い散り、美しい景色を作り出している。',
	'科技进步为人类社会带来了前所未有的机遇和挑战。',
	'젠레이어는 지능형 계약을 실행합니다.',
	'emoji 👍🏽 🇯🇵 👨‍👩‍👧 and symbols ∑∫√',
	'special tokens <s> </s> <mask> <bos> <eos> [CLS] [SEP] inline',
	'$GEN @genlayer #ai https://example.com/a?b=c',
	'x' * 300,
	'ΟΔΟΣ Σ σς',
	'a\x1cb \x1f c',
	'lstrip   <mask>  and rstrip',
	'non-special <2mass>added [@BOS@]tokens',
	'<s><s></s>',
	'unassigned \U000e0100 private  and control \x07',
]


@pytest.fixture(scope='module', params=sorted(REPOS))
def pair(request):
	repo, rev = REPOS[request.param]
	path = huggingface_hub.hf_hub_download(repo, 'tokenizer.json', revision=rev)
	ref = tokenizers.Tokenizer.from_file(path)
	ref.no_padding()
	return tokenizer_json.load(path), ref


@pytest.mark.parametrize('txt', TEXTS)
def test_matches_huggingface(pair, txt: str):
	ours, ref = pair
	ref.no_truncation()
	assert ours.tokenize(txt) == ref.encode(txt).ids


@pytest.mark.parametrize('max_length', [2, 5, 16])
def test_truncation_matches_huggingface(pair, max_length: int):
	ours, ref = pair
	ref.enable_truncation(max_length)
	for txt in TEXTS:
		assert ours.tokenize(txt, max_length=max_length) == ref.encode(txt).ids


def test_truncation_shorter_than_specials(pair):
	ours, _ = pair
	with pytest.raises(ValueError):
		ours.tokenize('text', max_length=1)


def test_unsupported_model():
	with pytest.raises(ValueError, match='WordLevel'):
		tokenizer_json.from_json({'model': {'type': 'WordLevel'}})
