{
  pkgs,
  runnersLib,
  deps,
  ...
}:
[
  (runnersLib.packageWithRunnerJSON {
    inherit (runnersLib.hashes.models.all-MiniLM-L6-v2) id hash;

    baseDerivation = pkgs.lib.cleanSource ./all-MiniLM-L6-v2;

    expr = {
      Seq = [
        {
          MapFile = {
            file = "model.onnx";
            to = "/models/all-MiniLM-L6-v2/model.onnx";
          };
        }
        {
          MapFile = {
            file = "model.json";
            to = "/models/all-MiniLM-L6-v2/model.json";
          };
        }
        {
          AddEnv = {
            name = "GENLAYER_EMBEDDINGS_MODELS";
            val = "/models/all-MiniLM-L6-v2:\${GENLAYER_EMBEDDINGS_MODELS}";
          };
        }
      ];
    };
  })
]
++ (runnersLib.toListExcluded runnersLib.hashes.models.bekko-embedding-v1-a25m-qint8 (
  let
    name = "bekko-embedding-v1-a25m-qint8";
  in
  runnersLib.packageWithRunnerJSON {
    inherit (runnersLib.hashes.models.${name}) id hash;

    baseDerivation = pkgs.runCommand "${name}-src" { } ''
      mkdir -p "$out"
      cp ${./${name}/model.json} "$out/model.json"
      cp ${deps."${name}-onnx"} "$out/model.onnx"
      cp ${deps.bekko-embedding-v1-a25m-tokenizer} "$out/tokenizer.json"
    '';

    # found by genlayer_embeddings under /models/<name>/, so no env entry
    expr = {
      MapFile = {
        file = "/";
        to = "/models/${name}/";
      };
    };
  }
))
