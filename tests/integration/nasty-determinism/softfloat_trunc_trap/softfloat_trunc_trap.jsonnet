local simple = import 'templates/simple_deploy.jsonnet';
local util = import 'templates/util.jsonnet';
{tags: util.features([['nasty-determinism', 'float'], ['runner', 'dependency']], 'stable') + ['wasm'],
	cranelift_only: 'it links the softfloat runner, and only a lone StartWasm runs on Winch',
	entry: util.addPaths([simple.run('${jsonnetDir}/${fileBaseName}.wat')])}
