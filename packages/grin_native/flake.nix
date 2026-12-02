{
  description = "Reproducible reference builds of grin_native's Rust library";

  inputs.dnix.url = "github:cypherstack/dnix";

  outputs = { self, dnix, ... }: dnix.lib.package {
    src = self;
    config = ./dnix.json;
  };
}
