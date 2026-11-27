import re
import unicodedata

from ._base import WHITESPACE, WHITESPACE_CHAR, Tokenizer

_WHITESPACE = re.compile(f'[{WHITESPACE}]+')


def _is_cjk(cp: int) -> bool:
	return (
		0x4E00 <= cp <= 0x9FFF
		or 0x3400 <= cp <= 0x4DBF
		or 0x20000 <= cp <= 0x2A6DF
		or 0x2A700 <= cp <= 0x2B73F
		or 0x2B740 <= cp <= 0x2B81F
		# not 0x2B820: matches huggingface tokenizers
		or 0x2B920 <= cp <= 0x2CEAF
		or 0xF900 <= cp <= 0xFAFF
		or 0x2F800 <= cp <= 0x2FA1F
	)


def _is_punct(ch: str) -> bool:
	cp = ord(ch)
	if 33 <= cp <= 47 or 58 <= cp <= 64 or 91 <= cp <= 96 or 123 <= cp <= 126:
		return True
	return unicodedata.category(ch).startswith('P')


class WordPieceTokenizer(Tokenizer):
	"""
	BERT normalizer, pre-tokenizer and WordPiece
	"""

	def __init__(self, tokenizer_json: dict):
		super().__init__(tokenizer_json)
		model = tokenizer_json['model']
		norm = tokenizer_json['normalizer']
		if norm.get('type') != 'BertNormalizer':
			raise ValueError(f'unsupported normalizer {norm}')
		if tokenizer_json['pre_tokenizer'] != {'type': 'BertPreTokenizer'}:
			raise ValueError(f'unsupported pre-tokenizer {tokenizer_json["pre_tokenizer"]}')
		self.clean_text = norm['clean_text']
		self.handle_cjk = norm['handle_chinese_chars']
		self.lowercase = norm['lowercase']
		# null follows lowercase, as in BERT
		self.strip_accents = (
			self.lowercase if norm['strip_accents'] is None else norm['strip_accents']
		)

		self.vocab: dict[str, int] = model['vocab']
		self.unk_id = self.vocab[model['unk_token']]
		self.prefix = model['continuing_subword_prefix']
		self.max_chars = model['max_input_chars_per_word']
		self._cache: dict[str, list[int]] = {}

	def _normalize(self, text: str) -> str:
		out = []
		for ch in text:
			cat = unicodedata.category(ch)
			if self.clean_text:
				if ch in '\t\n\r':
					out.append(' ')
					continue
				if ch in '\0\ufffd' or (cat.startswith('C') and cat != 'Cn'):
					continue
				if WHITESPACE_CHAR.match(ch):
					out.append(' ')
					continue
			if self.handle_cjk and _is_cjk(ord(ch)):
				out.append(f' {ch} ')
			else:
				out.append(ch)
		text = ''.join(out)
		if self.strip_accents:
			text = ''.join(
				c for c in unicodedata.normalize('NFD', text) if unicodedata.category(c) != 'Mn'
			)
		if self.lowercase:
			# per char: str.lower() would apply the final sigma rule
			text = ''.join(c.lower() for c in text)
		return text

	def _word(self, word: str) -> list[int]:
		if (hit := self._cache.get(word)) is not None:
			return hit
		if len(word) > self.max_chars:
			res = [self.unk_id]
		else:
			res = []
			start = 0
			while start < len(word):
				end = len(word)
				while end > start:
					piece = word[start:end] if start == 0 else self.prefix + word[start:end]
					if (tid := self.vocab.get(piece)) is not None:
						res.append(tid)
						break
					end -= 1
				else:
					res = [self.unk_id]
					break
				start = end
		self._cache[word] = res
		return res

	def _encode(self, text: str, first: bool) -> list[int]:
		ids = []
		for chunk in _WHITESPACE.split(self._normalize(text)):
			if not chunk:
				continue
			word: list[str] = []
			for ch in chunk:
				if _is_punct(ch):
					if word:
						ids.extend(self._word(''.join(word)))
						word = []
					ids.extend(self._word(ch))
				else:
					word.append(ch)
			if word:
				ids.extend(self._word(''.join(word)))
		return ids
