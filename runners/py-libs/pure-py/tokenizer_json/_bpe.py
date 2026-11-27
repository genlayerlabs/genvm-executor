import re

from ._base import Tokenizer, metaspace_prepend

_UNK = -1


class BpeTokenizer(Tokenizer):
	"""
	Byte-fallback BPE over Metaspace words, as in Gemma and Llama tokenizers
	"""

	def __init__(self, tokenizer_json: dict):
		super().__init__(tokenizer_json)
		model = tokenizer_json['model']
		if model.get('continuing_subword_prefix') or model.get('end_of_word_suffix'):
			raise ValueError('unsupported BPE affixes')
		if model.get('dropout'):
			raise ValueError('BPE dropout is not deterministic')
		norm = tokenizer_json['normalizer']
		if norm != {'type': 'Replace', 'pattern': {'String': ' '}, 'content': '▁'}:
			raise ValueError(f'unsupported normalizer {norm}')
		pre = tokenizer_json['pre_tokenizer']
		if pre.get('type') != 'Metaspace' or not pre.get('split', True):
			raise ValueError(f'unsupported pre-tokenizer {pre}')
		self.prepend = metaspace_prepend(pre)

		self.vocab: dict[str, int] = model['vocab']
		self.unk_id = self.vocab.get(model['unk_token']) if model.get('unk_token') else None
		self.fuse_unk = model.get('fuse_unk', False)
		self.byte_fallback = model.get('byte_fallback', False)
		self.bytes_ids = [self.vocab.get(f'<0x{b:02X}>') for b in range(256)]
		self.ignore_merges = model.get('ignore_merges', False)
		# (left, right) -> (rank, merged); a repeated pair keeps its last rank, as in huggingface
		self.merges: dict[tuple[int, int], tuple[int, int]] = {}
		for rank, m in enumerate(model['merges']):
			a, b = m.split(' ', 1) if isinstance(m, str) else m
			self.merges[(self.vocab[a], self.vocab[b])] = (rank, self.vocab[a + b])
		self._cache: dict[str, list[int]] = {}

	def _word(self, word: str) -> list[int]:
		if (hit := self._cache.get(word)) is not None:
			return hit
		if self.ignore_merges and (whole := self.vocab.get(word)) is not None:
			return [whole]
		# _UNK never merges
		syms: list[int] = []
		for ch in word:
			i = self.vocab.get(ch)
			if i is not None:
				syms.append(i)
			elif self.byte_fallback and (byte_ids := self._byte_ids(ch)) is not None:
				syms.extend(byte_ids)
			elif self.unk_id is not None and not (
				self.fuse_unk and syms and syms[-1] == _UNK
			):
				syms.append(_UNK)
		merges = self.merges
		while len(syms) > 1:
			best = None
			best_at = -1
			for k in range(len(syms) - 1):
				m = merges.get((syms[k], syms[k + 1]))
				if m is not None and (best is None or m[0] < best[0]):
					best = m
					best_at = k
			if best is None:
				break
			syms[best_at : best_at + 2] = [best[1]]
		# _UNK is only ever added with a known unk_id
		unk = self.unk_id
		res = syms if unk is None else [unk if s == _UNK else s for s in syms]
		self._cache[word] = res
		return res

	def _byte_ids(self, ch: str) -> list[int] | None:
		res = []
		for b in ch.encode('utf-8'):
			i = self.bytes_ids[b]
			if i is None:
				return None
			res.append(i)
		return res

	def _encode(self, text: str, first: bool) -> list[int]:
		text = text.replace(' ', '▁')
		if (
			text
			and not text.startswith('▁')
			and (self.prepend == 'always' or (self.prepend == 'first' and first))
		):
			text = '▁' + text
		out: list[int] = []
		for word in re.findall('▁?[^▁]+|▁', text):
			out.extend(self._word(word))
		return out
