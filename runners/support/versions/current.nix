let
  dev-mode = import ./dev-mode.nix;

  # gvm32 (Crockford Base32) — the encoding the executor uses for runner hash
  # ids. The embedded `uid` (consumed by `Depends`) MUST use this, matching the
  # on-disk runner paths and `hashToIDHash` in ../default.nix.
  gvm32 = import ../gvm32.nix;

  # A pin may also set `fork` (gating fork, null for this line's) and `supersedes` (gvm32
  # hash of the same id it replaces). hash-updater.py rewrites only `hash`, so both survive.
  src = rec {
    __prefix = "";

    top = {
      hash = fakeHash; # set to null/test to batch-set all others. set to fake-hash to proceed
    };

    models = {
      __prefix = "models-";

      all-MiniLM-L6-v2 = {
        hash = "sha256-2vGWIlrrjV11GirBD3tEQeZGNwOAwy8Spjvp7zkfUqo=";

        depends = [
          top
        ];
      };

      bekko-embedding-v1-a25m-qint8 = {
        hash = "sha256-jorcgAIh4QeT71TSy3aG9qVHV6iofPhMxwrgixeCeGY=";

        depends = [
          top
        ];
      };
    };

    pyLibs = {
      __prefix = "py-lib-";

      cloudpickle = {
        hash = "sha256-TN1BHLvPXx1J5rkT2XAFD5bd/pamqZaUSl+ECARlTm8=";
        depends = [
          top
        ];
      };
      protobuf = {
        hash = "sha256-gYRnaWpTTqH+7bH5dp2lmD3G2jKbezTiCFLj0UIU2hw=";
        depends = [
          top
        ];
      };

      word_piece_tokenizer = {
        hash = "sha256-SGfP6emJTAB1CqCE5hofj5k6RjKDHdLKM4SRR/BQL9o=";
        depends = [
          top
        ];
      };

      tokenizer_json = {
        hash = "sha256-TcruUVtUYtnS16aaUtO1UChf6kvHludfCcHmTU0e3gA=";
        depends = [
          top
        ];
      };

      genlayer-std = {
        hash = "sha256-Bsc/6heDdcWHZtqs4Mmcg8ul6W3W/UxCtLwRx6UE5Jk=";
        depends = [
          top
        ];
      };

      genlayer-embeddings = {
        hash = "sha256-uYV3BiTGWuPGC8xDI24OiV2Qq3rzaKDZlpyOK/hG2lk=";
        supersedes = "hqpree1t3470fnac2aeee1y5c2205k22bgk1p98sg8m3s1ndmxbg";

        depends = [
          models.all-MiniLM-L6-v2
          pyLibs.word_piece_tokenizer
          pyLibs.tokenizer_json
          pyLibs.protobuf
        ];
      };
    };

    cpython = {
      hash = "sha256-Hokchd7GUYWC7yjQxbBCPLM7um5Nn+yDan6VbaQ9qnY=";
      depends = [
        softfloat
      ];
    };

    softfloat = {
      hash = "sha256-2bJDpPcTRdQAFYrxxdM9NsfXEg/7G3mPScjbPdrbjAQ=";
      depends = [
        top
      ];
    };

    wrappers = {
      __prefix = "";
      py-genlayer = {
        hash = "sha256-n/y4JL0MKiC3hxUPH0AUUpVgEqSvSlkn2jPm2/dfMv4=";
        depends = [
          cpython
          pyLibs.cloudpickle
          pyLibs.genlayer-std
        ];
      };
      py-genlayer-multi = {
        hash = "sha256-9lPD5jbeW544T447E6oTckpGK1O6xIZWFypET/Er/1A=";
        depends = [
          cpython
          pyLibs.cloudpickle
          pyLibs.genlayer-std
        ];
      };
    };
  };

  hashHasSpecial = hsh: val: if val.hash == hsh then true else hashHasSpecialDeps hsh val;

  hashHasSpecialDeps =
    hsh: val:
    builtins.any (hashHasSpecial hsh) (if builtins.hasAttr "depends" val then val.depends else [ ]);

  deduceHash =
    val:
    if hashHasSpecial null val then
      null
    else if hashHasSpecial "test" val then
      "test"
    else
      val.hash;

  fakeHash = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

  checkHashes = (
    pref: name: val:
    if builtins.hasAttr "__prefix" val then
      builtins.foldl' (acc: item: acc + item) "" (
        builtins.map (name: checkHashes (pref + val.__prefix) name val.${name}) (
          builtins.filter (name: name != "__prefix") (builtins.attrNames val)
        )
      )
    else if val.hash == null then
      ""
    else if val.hash == "test" then
      (if dev-mode then "" else "set ${pref + name} hash to 'null'\n")
    else if hashHasSpecialDeps null val then
      "set ${pref + name} hash to null\n"
    else if hashHasSpecialDeps null val then
      "set ${pref + name} hash to 'test'\n"
    else
      ""
  );

  transform = (
    pref: name: val:
    if builtins.hasAttr "__prefix" val then
      builtins.listToAttrs (
        builtins.map (name: {
          inherit name;
          value = transform (pref + val.__prefix) name val.${name};
        }) (builtins.filter (name: name != "__prefix") (builtins.attrNames val))
      )
    else
      let
        deducedHashBase = deduceHash val;
        deducedHash =
          if deducedHashBase == "error" then
            builtins.throw "set ${pref + name} hash to null"
          else
            deducedHashBase;
        hashSRI = if deducedHash == null then fakeHash else deducedHash;
        hash32 =
          if deducedHash == "test" then
            "test"
          else
            gvm32.encodeHex (
              builtins.convertHash {
                hash = hashSRI;
                toHashFormat = "base16";
              }
            );
      in
      rec {
        id = pref + name;

        hash = hashSRI;

        uid = "${id}:${hash32}";

        excludeFromBuild = hashHasSpecialDeps null val;

        fork =
          if val ? available-after then
            throw "${id}: `available-after` is not supported, gate the pin with `fork`"
          else
            val.fork or null;
        supersedes = val.supersedes or null;
      }
  );
in
builtins.seq (
  let
    errs = checkHashes "" "" src;
  in
  if errs != "" then builtins.throw errs else null
) (transform "" "" src)
