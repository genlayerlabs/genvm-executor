# Frozen runners: superseded hashes the line still ships for replay, listed in
# the manifest but never as `latest`
{
  runnersLib,
  ...
}:
let
  archived = [ ];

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
