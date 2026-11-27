# {
#   "Seq": [
#     { "Depends": "py-lib-genlayer-embeddings:hqpree1t3470fnac2aeee1y5c2205k22bgk1p98sg8m3s1ndmxbg" },
#     { "Depends": "py-genlayer:test" }
#   ]
# }

import genlayer as gl
import genlayer_embeddings as gle


class Contract(gl.contract.Contract):
	@gl.public.write
	def main(self):
		print(gle.SentenceTransformer('all-MiniLM-L6-v2')('what is genlayer?').sum())
