# Frozen runners: superseded hashes the line still ships for replay, listed in
# the manifest but never as `latest`
{
  runnersLib,
  ...
}:
let
  archived = [
    {
      id = "py-lib-genlayer-embeddings";
      hash = "sha256-je2HODoZDgfVTBKc5wfFYIQCzEJcJhslGYIoPIatp1c=";
      zip = ./py-lib-genlayer-embeddings/hqpree1t3470fnac2aeee1y5c2205k22bgk1p98sg8m3s1ndmxbg.zip;
      # the `Depends` of its runner.json
      depends = [
        "py-lib-word_piece_tokenizer:91kwztf9h5600x8am22ec6gzhyckmhhjgcex5jhkgj8mfw2g5zd0"
        "py-lib-protobuf:g626etbaad7a3zqdp7wqd7d5k0ywdphjkdxk9rg8abhx2ggmv8e0"
        "models-all-MiniLM-L6-v2:vbrsc8jtxe6ntx8t5b0gyyt487k4cdr3g31jy4n67fmyye8zaan0"
      ];
    }
  ];

  runners = builtins.map (x: runnersLib.packageArchived (removeAttrs x [ "depends" ])) archived;

  # a dependency must stay shipped: re-pinning it needs archiving the old hash too
  shipped =
    builtins.map (pin: pin.uid) (builtins.attrValues runnersLib.pinsById)
    ++ builtins.map (r: r.uid) runners;
  unshipped = builtins.concatMap (
    x:
    builtins.map (dep: "archived runner ${x.id} depends on unshipped ${dep}") (
      builtins.filter (dep: !builtins.elem dep shipped) x.depends
    )
  ) archived;
in
if unshipped != [ ] then throw (builtins.concatStringsSep "\n" unshipped) else runners
