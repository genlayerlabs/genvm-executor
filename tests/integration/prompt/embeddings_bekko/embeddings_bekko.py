# {
#   "Seq": [
#     { "Depends": "models-bekko-embedding-v1-a25m-qint8:test" },
#     { "Depends": "py-lib-genlayer-embeddings:test" },
#     { "Depends": "py-genlayer:test" }
#   ]
# }

import genlayer as gl
import genlayer_embeddings as gle
import numpy as np

TEXTS = [
	'GenLayer runs intelligent contracts.',
	'젠레이어는 지능형 계약을 실행합니다.',
	'GenLayer 运行智能合约。',
	'The cat is sleeping on the sofa.',
]


class Contract(gl.contract.Contract):
	@gl.public.write
	def main(self, det: bool):
		def nd_block():
			model = gle.SentenceTransformer('bekko-embedding-v1-a25m-qint8')
			embs = np.stack([model(t) for t in TEXTS])
			print(embs.shape, embs.dtype, embs.sum())
			print(np.round(embs @ embs[0], 3).tolist())

		if det:
			nd_block()
		else:
			gl.eq_principle.strict_eq(nd_block)

	@gl.public.write
	def long(self):
		# 883 tokens
		text = 'GenLayer runs intelligent contracts on a network of validators. ' * 80
		print(gle.SentenceTransformer('bekko-embedding-v1-a25m-qint8')(text).sum())
