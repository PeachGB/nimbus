#!/usr/bin/env bash
# Invented data only. LOCAL points at the demo folder instead of $HOME.
set -e
mkdir -p .config/.nimbus local/downloads vaults/fs-docs/data/2025
printf 'default_local_vault = true\nlocal_vault_path = "/tmp/home/local"\n' > .config/.nimbus/cli_config.toml
# Git keeps no file times, and the pictures show them.
find local vaults -exec touch -d 2026-06-15T09:30:00Z {} +
for vault in cmd fs-docs fs-photos nested; do nimbus-cli new "/tmp/home/vaults/$vault/vault.toml"; done
