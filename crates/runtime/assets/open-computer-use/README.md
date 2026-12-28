# Open Computer Use 1.1.7

These are the native runtime assets from the [published npm archive](https://registry.npmjs.org/open-computer-use/-/open-computer-use-1.1.7.tgz) for [upstream revision 375f19f](https://github.com/iFurySt/open-computer-use/tree/375f19f37d1430764fe6bbea78c54c4fdfb4e3da). See the [license](LICENSE) and [third-party notices](THIRD_PARTY_NOTICES.md).

Optimal embeds one target's compressed files and JSON manifest. The manifest records each file's name, executable bit, uncompressed size and SHA-256 in stream order. Windows and Linux each use one executable. The universal macOS app retains its signed bundle structure. Optimal invokes only the main executable in `mcp` mode. No npm install or postinstall script runs.

To reproduce the assets, save the archive above in the repository root as `open-computer-use-1.1.7.tgz` and run the following from that directory.

```sh
python -B scripts/vendor_computer_use.py open-computer-use-1.1.7.tgz
```

The [importer](../../../../scripts/vendor_computer_use.py) checks the pinned npm SHA-512 before reading any files. Compare the manifests when changing compression libraries. To update the dependency, review the upstream diff, update the pinned archive digest and revision, regenerate the assets and run the driver discovery and platform tests.
