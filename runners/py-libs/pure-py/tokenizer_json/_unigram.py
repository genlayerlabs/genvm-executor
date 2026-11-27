import base64
import re
import struct
import unicodedata

from ._base import WHITESPACE, Tokenizer, flatten, metaspace_prepend


def _extends(prev: str, ch: str) -> bool:
	o, p = ord(ch), ord(prev)
	if unicodedata.category(ch) in ('Mn', 'Mc', 'Me') or o in (0x200D, 0xFE0E, 0xFE0F):
		return True
	if 0x1F3FB <= o <= 0x1F3FF or 0xE0020 <= o <= 0xE007F:
		return True
	if p == 0x200D:
		return True
	# Hangul L+V/LV, LV/V+T, T+T
	if 0x1100 <= p <= 0x115F and (0x1100 <= o <= 0x11A7 or 0xAC00 <= o <= 0xD7A3):
		return True
	if (
		0x1160 <= p <= 0x11A7 or (0xAC00 <= p <= 0xD7A3 and (p - 0xAC00) % 28 == 0)
	) and 0x1160 <= o <= 0x11FF:
		return True
	if 0x11A8 <= p <= 0x11FF and 0x11A8 <= o <= 0x11FF:
		return True
	return False


def _graphemes(text: str) -> list[str]:
	"""
	Approximate extended grapheme clusters, enough for the precompiled charsmap
	"""
	out: list[str] = []
	ri_run = 0
	for ch in text:
		is_ri = 0x1F1E6 <= ord(ch) <= 0x1F1FF
		if out and (_extends(out[-1][-1], ch) or (is_ri and ri_run % 2 == 1)):
			out[-1] += ch
		else:
			out.append(ch)
		ri_run = ri_run + 1 if is_ri else 0
	return out


class _Charsmap:
	"""
	SentencePiece precompiled normalization: a double-array trie over UTF-8
	"""

	def __init__(self, blob: bytes):
		trie_size = struct.unpack_from('<I', blob, 0)[0]
		self.units = struct.unpack_from(f'<{trie_size // 4}I', blob, 4)
		self.normalized = blob[4 + trie_size :]

	@staticmethod
	def _offset(u: int) -> int:
		return (u >> 10) << ((u & (1 << 9)) >> 6)

	def _first_match(self, key: bytes) -> int | None:
		units = self.units
		pos = self._offset(units[0])
		for c in key:
			pos ^= c
			u = units[pos]
			if (u & ((1 << 31) | 0xFF)) != c:
				return None
			pos ^= self._offset(u)
			if (u >> 8) & 1:
				return units[pos] & ((1 << 31) - 1)
		return None

	def _transform(self, chunk: str) -> str | None:
		idx = self._first_match(chunk.encode('utf-8'))
		if idx is None:
			return None
		end = self.normalized.index(b'\0', idx)
		return self.normalized[idx:end].decode('utf-8')

	def normalize(self, text: str) -> str:
		out = []
		for g in _graphemes(text):
			if len(g.encode('utf-8')) < 6 and (r := self._transform(g)) is not None:
				out.append(r)
				continue
			for ch in g:
				r = self._transform(ch)
				out.append(ch if r is None else r)
		return ''.join(out)


_WHITESPACE = re.compile(f'[{WHITESPACE}]+')


class UnigramTokenizer(Tokenizer):
	"""
	SentencePiece unigram, as in XLM-RoBERTa tokenizers
	"""

	def __init__(self, tokenizer_json: dict):
		super().__init__(tokenizer_json)
		self.charsmap = None
		self.replaces: list[tuple[re.Pattern, str]] = []
		for norm in flatten(tokenizer_json['normalizer'], 'normalizers'):
			if norm['type'] == 'Precompiled':
				self.charsmap = _Charsmap(base64.b64decode(norm['precompiled_charsmap']))
			elif norm['type'] == 'Replace' and 'Regex' in norm['pattern']:
				self.replaces.append((re.compile(norm['pattern']['Regex']), norm['content']))
			else:
				raise ValueError(f'unsupported normalizer {norm["type"]}')
		self.whitespace_split = False
		self.prepend = 'always'
		for pre in flatten(tokenizer_json['pre_tokenizer'], 'pretokenizers'):
			if pre['type'] == 'WhitespaceSplit':
				self.whitespace_split = True
			elif pre['type'] == 'Metaspace' and pre.get('split', True):
				self.prepend = metaspace_prepend(pre)
			else:
				raise ValueError(f'unsupported pre-tokenizer {pre}')

		model = tokenizer_json['model']
		if model.get('byte_fallback'):
			raise ValueError('unigram byte fallback is not supported')
		self.unk_id = model['unk_id']
		self.pieces = {p: (i, s) for i, (p, s) in enumerate(model['vocab'])}
		self.max_len = max(len(p) for p, _ in model['vocab'])
		self.unk_score = min(s for _, s in model['vocab']) - 10.0

	def _viterbi(self, word: str) -> list[int]:
		n = len(word)
		# (score, start, token) of the best path ending at each position
		best = [(-float('inf'), -1, -1)] * (n + 1)
		best[0] = (0.0, -1, -1)
		for i in range(n):
			score_i = best[i][0]
			if score_i == -float('inf'):
				continue
			matched_single = False
			for j in range(i + 1, min(n, i + self.max_len) + 1):
				hit = self.pieces.get(word[i:j])
				if hit is None:
					continue
				if j == i + 1:
					matched_single = True
				cand = score_i + hit[1]
				if cand > best[j][0]:
					best[j] = (cand, i, hit[0])
			if not matched_single:
				cand = score_i + self.unk_score
				if cand > best[i + 1][0]:
					best[i + 1] = (cand, i, self.unk_id)
		ids = []
		j = n
		while j > 0:
			_, i, tok = best[j]
			if not (tok == self.unk_id and ids and ids[-1] == self.unk_id):
				ids.append(tok)
			j = i
		ids.reverse()
		return ids

	def _encode(self, text: str, first: bool) -> list[int]:
		if self.charsmap is not None:
			text = self.charsmap.normalize(text)
		for pat, repl in self.replaces:
			text = pat.sub(repl, text)
		ids = []
		chunks = (
			[c for c in _WHITESPACE.split(text) if c] if self.whitespace_split else [text]
		)
		for k, chunk in enumerate(chunks):
			if not chunk:
				continue
			chunk = chunk.replace(' ', '▁')
			if not chunk.startswith('▁') and (
				self.prepend == 'always' or (self.prepend == 'first' and first and k == 0)
			):
				chunk = '▁' + chunk
			for word in re.findall('▁?[^▁]+|▁', chunk):
				ids.extend(self._viterbi(word))
		return ids
