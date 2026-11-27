import re

# rust's char::is_whitespace, unlike str.isspace, excludes U+001C..U+001F
WHITESPACE = '\t\n\x0b\x0c\r \x85\xa0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000'
WHITESPACE_CHAR = re.compile(f'[{WHITESPACE}]')


def flatten(x: dict | None, key: str) -> list[dict]:
	if x is None:
		return []
	return x[key] if x['type'] == 'Sequence' else [x]


def metaspace_prepend(pre: dict) -> str:
	if pre.get('replacement', '▁') != '▁':
		raise ValueError(f'unsupported Metaspace replacement {pre["replacement"]!r}')
	if 'prepend_scheme' in pre:
		scheme = pre['prepend_scheme']
	else:
		scheme = 'always' if pre.get('add_prefix_space', True) else 'never'
	if scheme not in ('always', 'first', 'never'):
		raise ValueError(f'unsupported Metaspace prepend scheme {scheme!r}')
	return scheme


class Tokenizer:
	"""
	A ``tokenizer.json`` pipeline for a single sequence: added tokens, then the
	model-specific normalizer, pre-tokenizer and model, then the post-processor
	template
	"""

	def __init__(self, tokenizer_json: dict):
		self.added: dict[str, tuple[int, bool, bool]] = {}
		for tok in tokenizer_json.get('added_tokens', []):
			if tok['normalized'] or tok['single_word']:
				raise ValueError(f'unsupported added token {tok["content"]!r}')
			self.added[tok['content']] = (tok['id'], tok['lstrip'], tok['rstrip'])
		alts = sorted(self.added, key=len, reverse=True)
		self._added_re = re.compile('|'.join(map(re.escape, alts))) if alts else None

		self.head: list[int] = []
		self.tail: list[int] = []
		post = tokenizer_json.get('post_processor')
		if post is not None:
			if post['type'] != 'TemplateProcessing':
				raise ValueError(f'unsupported post-processor {post["type"]}')
			seen_seq = False
			for item in post['single']:
				if 'Sequence' in item:
					seen_seq = True
				else:
					ids = post['special_tokens'][item['SpecialToken']['id']]['ids']
					(self.tail if seen_seq else self.head).extend(ids)

	def _encode(self, text: str, first: bool) -> list[int]:
		"""
		Encodes a span free of added tokens; ``first`` is whether it starts the input
		"""
		raise NotImplementedError()

	def tokenize(self, text: str, *, max_length: int | None = None) -> list[int]:
		"""
		:param max_length: total length cap, special tokens included; the text is
			truncated from the right, as huggingface ``tokenizers`` does
		:returns: token ids, with the post-processor's special tokens
		"""
		body: list[int] = []
		pos = 0
		if self._added_re is not None:
			for m in self._added_re.finditer(text):
				if m.start() < pos:
					continue
				tid, lstrip, rstrip = self.added[m.group()]
				start = m.start()
				if lstrip:
					while start > pos and WHITESPACE_CHAR.match(text[start - 1]):
						start -= 1
				if start > pos:
					body.extend(self._encode(text[pos:start], pos == 0))
				body.append(tid)
				pos = m.end()
				if rstrip:
					while pos < len(text) and WHITESPACE_CHAR.match(text[pos]):
						pos += 1
		if pos < len(text):
			body.extend(self._encode(text[pos:], pos == 0))
		if max_length is not None:
			keep = max_length - len(self.head) - len(self.tail)
			if keep < 0:
				raise ValueError(f'max_length {max_length} is shorter than the special tokens')
			del body[keep:]
		return [*self.head, *body, *self.tail]
