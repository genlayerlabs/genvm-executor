"""
Pure-python inference for huggingface ``tokenizer.json`` files: BPE, Unigram and
WordPiece models with the pipelines that sentence-embedding models use
"""

__all__ = ('Tokenizer', 'from_json', 'load')

import json

from ._base import Tokenizer


def from_json(tokenizer_json: dict) -> Tokenizer:
	"""
	:raises ValueError: on a pipeline component this library does not implement
	"""
	match tokenizer_json['model']['type']:
		case 'BPE':
			from ._bpe import BpeTokenizer

			return BpeTokenizer(tokenizer_json)
		case 'Unigram':
			from ._unigram import UnigramTokenizer

			return UnigramTokenizer(tokenizer_json)
		case 'WordPiece':
			from ._wordpiece import WordPieceTokenizer

			return WordPieceTokenizer(tokenizer_json)
		case kind:
			raise ValueError(f'unsupported tokenizer model {kind}')


def load(path: str) -> Tokenizer:
	with open(path, encoding='utf-8') as f:
		return from_json(json.load(f))
