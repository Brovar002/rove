# Additional upstream notices

Some published crate archives declare a license in Cargo.toml but omit the license file. The [notice generator](../../scripts/update-notices.py) uses these local copies so the release script never needs to retrieve notices from a website.

| Text | Source |
| --- | --- |
| [Blade MIT](LICENSE-BLADE-MIT) | [blade-graphics 0.7.1](https://github.com/kvark/blade/blob/88b6c64cd7a32dd933acc4e5266808a07143ce84/LICENSE) and [blade-util 0.3.0](https://github.com/kvark/blade/blob/23e378613440513e1045f4e0f7c5979e67645d3b/LICENSE) |
| [Taffy MIT and Stretch attribution](LICENSE-TAFFY-MIT) | [Taffy 0.9.0](https://github.com/DioxusLabs/taffy/blob/599b1b7d7410d97e13bafc4c01fbe6d7a9cf060a/LICENSE.md) |
| [objc2 licensing statement](LICENSE-OBJC2-NOTICE) | [objc2 0.6.5](https://github.com/madsmtm/objc2/blob/d7d2fa23ceaa5e6096c923b081040e5d81b3b9df/LICENSE.md). The generator also includes the MIT text. |
| [CC0 1.0](LICENSE-CC0) | Standard CC0 text from the [imgref 1.12.3 archive](https://crates.io/crates/imgref/1.12.3), used for hexf-parse. |

For a crate that offers Apache 2.0 or MIT and omits the corresponding text, the generator can use the existing shared [Apache](../LICENSE-IMAGE-APACHE) or [MIT](../LICENSE-IMAGE-MIT) text. The package index lists author names where available. Review exceptions when updating dependencies.

Run `python3 scripts/update-notices.py --check` with Python 3.9 or later and the locked crates cached for Apple Silicon and Intel macOS. This checks that the committed notices match the generated output. It does not review the legal terms or audit non-Cargo components.
