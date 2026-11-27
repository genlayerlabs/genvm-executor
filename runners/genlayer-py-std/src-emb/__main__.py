import argparse
from pathlib import Path

from genlayer_embeddings.model_wrappers import precompile

arg_parser = argparse.ArgumentParser()
arg_parser.add_argument('--model-json', type=str, required=True)
arg_parser.add_argument('--output-py', type=str, required=True)
args = arg_parser.parse_args()

Path(args.output_py).write_text(precompile(Path(args.model_json)))
