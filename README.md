# rdtc

A Device Tree Compiler in pure Rust: a library, and a command line tool that
takes the same options as `dtc`. For the same input and options it writes the
same `.dtb`, byte for byte.

No `unsafe`, no C, no dependencies.

## Command line

```sh
cargo install --path crates/rdtc-cli
rdtc -I dts -O dtb -o board.dtb board.dts
rdtc -@ -o overlay.dtbo overlay.dtso
make DTC=rdtc dtbs          # in a Linux tree
```

`rdtc --help` lists the options: `-q -I -o -O -V -d -R -S -p -a -b -f -i -s -H
-W -E -@ -L -A -h -v` and their long forms. Exit codes are those of dtc: 1 for
input that cannot be read or parsed, 2 for failed checks.

## Library

```rust
let mut tree = rdtc::parse_dts_file("board.dts", &[])?.tree;
rdtc::check(&mut tree, &rdtc::CheckOptions::default())?;  // resolves references
let chosen = tree.add_node(tree.root(), "chosen");
tree.set_property(chosen, "bootargs", "console=ttyS0");
let (blob, _warnings) = tree.to_dtb(&rdtc::DtbOptions::default())?;

let (tree, _warnings) = rdtc::Tree::from_dtb(&blob)?;
print!("{}", tree.to_dts());
```

In a `build.rs`, `rdtc::compile("board.dts")?` returns the blob.

## How close it is to dtc

Compared with dtc 1.8.1:

| Input | Result |
| --- | --- |
| dtc's own test sources, 152 files | exit code and blob identical for all; 119 compile, 33 are rejected by both |
| Own cases in `tests/cases`, 33 files | exit code and blob identical for all |
| Linux board files and overlays (commit a79543c10b20), 4335 files | blobs identical for all, with and without `-@` |

`tests/golden/status.txt` has the result for each file. The harness has a list
of known mismatches, which is empty.

Blobs decompile to the same text as dtc's, and compile back to the same blob,
for the corpus and for the quarter of the Linux files that this was run on.
Three corpus files are an exception, `overlay_bad_fixup_{bad_index,empty_index,
index_trailing}.dts`: they contain invalid `__fixups__` offsets, which dtc
rewrites as well.

### Deliberate differences

Blobs, or whether a blob is written:

- A `//` comment on the last line may lack a newline. dtc reports a syntax error.
- A byte above 0x7f outside of strings and comments is an error. dtc takes it for
  the end of the file and silently ignores the rest.
- `/delete-property/ name;` is accepted for a node without such a property.
- When a blob has a `__fixups__` entry with an invalid offset, that entry is
  rewritten. dtc also drops the valid entries next to it.
- Node and property names in a blob must be valid UTF-8.
- Nodes may be nested 512 deep, and expressions 128 deep.
- `-S`, `-p` and similar options reject arguments that are not numbers. dtc reads
  `-S abc` as 0.
- dtc crashes on some inputs, for example `-V 3 -@ -s` together, and on
  references inside values that it takes for strings. rdtc does not.

Printed source:

- An empty value such as `<>, <1>` prints as valid source. dtc prints
  `< <0x01>`.
- The data of `/incbin/` is printed when other values follow it. dtc drops it.

Messages:

- Messages that dtc prints without a line break have one.
- "references non-existing property" names the property and the node in the right
  order; dtc swaps them.
- An empty alias is shown as `()`, not `(null)`. A few messages about names in
  deleted nodes and about syntax errors at a NUL byte also differ in wording or
  column.

## Checks

All 89 checks of dtc 1.8.1 are implemented, with the same names, defaults and
order. `-W name`, `-W no-name`, `-E name` and `-E no-name` work as in dtc.

Errors by default: `duplicate_node_names`, `duplicate_property_names`,
`node_name_chars`, `node_name_format`, `node_name_not_empty`,
`property_name_chars`, `name_is_string`, `name_properties`, `duplicate_label`,
`explicit_phandles`, `phandle_references`, `path_references`,
`omit_unused_nodes`.

Warnings by default:

- Property types: `address_cells_is_cell`, `size_cells_is_cell`,
  `device_type_is_string`, `model_is_string`, `status_is_string`,
  `label_is_string`, `compatible_is_string_list`, `names_is_string_list`
- Addresses: `addr_size_cells`, `reg_format`, `ranges_format`,
  `dma_ranges_format`, `unit_address_vs_reg`, `unit_address_format`,
  `avoid_default_addr_size`, `avoid_unnecessary_addr_size`,
  `unique_unit_address`
- Buses: `pci_bridge`, `pci_device_reg`, `pci_device_bus_num`,
  `simple_bus_bridge`, `simple_bus_reg`, `i2c_bus_bridge`, `i2c_bus_reg`,
  `spi_bus_bridge`, `spi_bus_reg`
- Phandles with arguments, each as `*_property` and `*_is_cell`: `clocks`,
  `cooling_device`, `dmas`, `hwlocks`, `interrupts_extended`, `io_channels`,
  `iommus`, `mboxes`, `msi_parent`, `mux_controls`, `phys`, `power_domains`,
  `pwms`, `resets`, `sound_dai`, `thermal_sensors`; also `gpios_property`
- Interrupts: `interrupts_property`, `interrupt_provider`, `interrupt_map`
- Other: `node_name_vs_property_name`, `chosen_node_is_root`,
  `chosen_node_bootargs`, `chosen_node_stdout_path`,
  `obsolete_chosen_interrupt_controller`, `alias_paths`, `graph_nodes`,
  `graph_port`, `graph_endpoint`

Off by default: `property_name_chars_strict`, `node_name_chars_strict`,
`unique_unit_address_if_enabled`, `deprecated_gpio_property`, `always_fail`.

## Not included

- `fdtget`, `fdtput`, `fdtdump`, `fdtoverlay`, and libfdt itself
- `-I fs`, `-O asm`, `-O yaml`
- `-T` (annotated output)

## Tests

```sh
cargo test                       # uses dtc as well if it is on PATH
RDTC_BLESS=1 cargo test golden   # records tests/golden again, from dtc
tests/kernel.sh ~/src/linux      # every board file of a Linux tree
cargo +nightly fuzz run source   # or: blob
```

Without dtc, `cargo test` compares with the recorded files in `tests/golden`.
With it, both tools run on every file with eight sets of options, and their
messages are compared too. Another version of dtc may give other results.

## Licence and origin

MIT or Apache-2.0, at your option.

This is not a translation of dtc. It was written from the Devicetree
Specification, dtc's manual and test sources, and the behaviour of the dtc
binary, without consulting dtc's C source.

`tests/dtc-corpus` holds test sources from dtc under their own licence, see the
README there. `tests/golden` is what dtc makes of them. Neither is part of the
crates.
