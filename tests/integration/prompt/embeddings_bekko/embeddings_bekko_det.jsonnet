local simple = import 'templates/simple_deploy_then_write.jsonnet';
local util = import 'templates/util.jsonnet';
{tags: util.features([['prompt', 'embedding'], ['nasty-determinism', 'float'], ['nondet']], 'stable') + ['python', 'slow'],
	entry: util.addPaths([simple.run('${jsonnetDir}/embeddings_bekko.py', 'main', [false])])}
