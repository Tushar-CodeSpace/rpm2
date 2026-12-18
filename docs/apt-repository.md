# APT Repository & Debian Packaging

`rpm` is distributed as the Debian/Ubuntu package **`rpm2`** via a GPG-signed APT repository hosted on GitHub Pages (`gh-pages`).

## Installing & Updating via `apt`

Quick one-line setup:

```bash
curl -fsSL https://tushar-codespace.github.io/rpm2/install-apt.sh | sudo bash
```

Or configure the keyring and source list manually:

```bash
sudo mkdir -p /etc/apt/keyrings
curl -fsSL https://tushar-codespace.github.io/rpm2/KEY.gpg | sudo gpg --dearmor -o /etc/apt/keyrings/rpm2.gpg
echo "deb [signed-by=/etc/apt/keyrings/rpm2.gpg] https://tushar-codespace.github.io/rpm2 stable main" | sudo tee /etc/apt/sources.list.d/rpm2.list
sudo apt update
sudo apt install rpm2
```

To upgrade to newer releases:

```bash
sudo apt update && sudo apt upgrade
```

## What the `.deb` Package Installs

- `/usr/bin/rpm2` — Release binary
- `/usr/local/bin/rpm` — Symlink created by `postinst` if no conflicting `rpm` binary exists on the host (removed cleanly on uninstall if it points to `/usr/bin/rpm2`)
- `/lib/systemd/system/rpm2.service` — Optional system service template (disabled by default; configure `User=`/`HOME=` override via `systemctl edit rpm2` before enabling)
- `/usr/share/doc/rpm2/` — `README.md` and `LICENSE`

## Building a `.deb` Locally

```bash
cargo build --release
./scripts/build-deb.sh 0.1.0 amd64 target/release/rpm dist
```

Inspect or install locally:

```bash
dpkg-deb -I dist/rpm2_0.1.0_amd64.deb
sudo apt install ./dist/rpm2_0.1.0_amd64.deb
```

## Automated Release & APT Publishing (`.github/workflows/release.yml`)

Pushing a version tag (`git tag v0.1.1 && git push origin v0.1.1`) triggers the release workflow:

1. Compiles native release binaries for `amd64` (`x86_64-unknown-linux-gnu`) and `arm64` (`aarch64-unknown-linux-gnu`).
2. Builds `.deb` packages with `scripts/build-deb.sh` and uploads them to the GitHub Release.
3. Updates the `gh-pages` branch with `pool/main/`, `dists/stable/main/binary-{amd64,arm64}/Packages(.gz)`, `Release`, `Release.gpg`, `InRelease`, and `KEY.gpg` signed with the `APT_GPG_PRIVATE_KEY` repository secret.
