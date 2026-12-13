#!/usr/bin/env bash
# Downloads the fonts that krust bundles from their upstream releases and
# checks them against SHA256SUMS. Both families are under the SIL Open Font
# License 1.1, whose text sits next to the fonts.
#
#   bash app/assets/fonts/fetch.sh
set -euo pipefail
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

curl -fsSL -o "$tmp/geist.zip" \
  https://github.com/vercel/geist-font/releases/download/v1.10.0/geist-font-v1.10.0.zip
curl -fsSL -o "$tmp/mono.zip" \
  https://github.com/JetBrains/JetBrainsMono/releases/download/v2.304/JetBrainsMono-2.304.zip

for weight in Regular Medium SemiBold Bold; do
  unzip -p "$tmp/geist.zip" "geist-font/Geist/ttf/Geist-$weight.ttf" > "Geist-$weight.ttf"
done
unzip -p "$tmp/geist.zip" geist-font/OFL.txt > Geist-OFL.txt
for weight in Regular Bold; do
  unzip -p "$tmp/mono.zip" "fonts/ttf/JetBrainsMono-$weight.ttf" > "JetBrainsMono-$weight.ttf"
done
unzip -p "$tmp/mono.zip" OFL.txt > JetBrainsMono-OFL.txt

sha256sum -c SHA256SUMS
