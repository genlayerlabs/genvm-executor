Runners
=======

Runners are language runtimes compiled to WebAssembly that execute inside GenVM.
For the Python SDK, this includes CPython and supporting libraries (cloudpickle,
protobuf, embeddings, etc.) compiled to WASM.

Each runner is identified by a content hash. When GenVM executes a contract, it
loads the specific runner versions declared in the contract's dependencies.

Using Runners
-------------

In your contract's first line, specify the runner dependency, with a hash from :doc:`/python-sdk/available-runners`:

.. code-block:: python

   # { "Depends": "py-genlayer:<hash>" }

For multi-file contracts, use ``py-genlayer-multi`` instead.

For contracts using embeddings or semantic search, add ``py-lib-genlayer-embeddings``
before the main runner using a Seq block:

.. code-block:: python

   # {
   #   "Seq": [
   #     { "Depends": "py-lib-genlayer-embeddings:<hash>" },
   #     { "Depends": "py-genlayer:<hash>" }
   #   ]
   # }

It bundles ``all-MiniLM-L6-v2``. Any other embedding model is a runner of its own,
named ``models-<model>``, added to the same block in any position:

.. code-block:: python

   # {
   #   "Seq": [
   #     { "Depends": "models-bekko-embedding-v1-a25m-qint8:<hash>" },
   #     { "Depends": "py-lib-genlayer-embeddings:<hash>" },
   #     { "Depends": "py-genlayer:<hash>" }
   #   ]
   # }

   import genlayer_embeddings as gle

   embed = gle.SentenceTransformer('bekko-embedding-v1-a25m-qint8')
   vector = embed('text')  # numpy.float32, shape (384,), unit length

``bekko-embedding-v1-a25m-qint8`` is multilingual and reads up to 2048 tokens,
about a minute per 900; ``all-MiniLM-L6-v2`` is English-only and reads up to 512.
Longer input is truncated with a warning

For the full runner specification, see :doc:`/spec/02-execution-environment/04-runners`.

For version history and what changed, see the :doc:`Changelog </python-sdk/changelog>`.

For list of available runners and their hashes, see :doc:`/python-sdk/available-runners`.
