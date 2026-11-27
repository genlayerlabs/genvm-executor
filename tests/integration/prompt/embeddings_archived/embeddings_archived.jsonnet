local simple = import 'templates/simple_deploy_then_write.jsonnet';
local util = import 'templates/util.jsonnet';
{tags: util.features([['prompt', 'embedding']], 'stable') + ['python', 'slow'],
	entry: util.addPaths([simple.run('${jsonnetDir}/embeddings_archived.py', 'main', [])])}
