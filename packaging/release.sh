#!/bin/bash
# Point Formula/gauge.rb at a released tag.
#
#   git tag -a v0.3.0 -m "Gauge 0.3.0" && git push origin v0.3.0
#   ./packaging/release.sh 0.3.0
#
# The tag must be pushed first: GitHub builds the source tarball from it, and
# its checksum cannot be known until it exists.
set -euo pipefail

version="${1:?usage: release.sh <version>}"
tag="v${version}"
root="$(cd "$(dirname "$0")/.." && pwd)"
formula="${root}/Formula/gauge.rb"
url="https://github.com/manuu-r/homebrew-tap/archive/refs/tags/${tag}.tar.gz"

echo "Fetching ${url}"
archive="$(mktemp)"
trap 'rm -f "$archive"' EXIT
curl --disable --fail --retry 4 --retry-all-errors --retry-delay 2 \
  --silent --show-error --location "$url" --output "$archive"
test "$(gzip -dc "$archive" | git get-tar-commit-id)" = "$(git rev-parse "$tag^{commit}")"
checksum="$(shasum -a 256 "$archive" | cut -d' ' -f1)"

/usr/bin/sed -i '' \
  -e "s|^  url \".*\"$|  url \"${url}\"|" \
  -e "s|^  sha256 \".*\"$|  sha256 \"${checksum}\"|" \
  "${formula}"

# Bottle checksums belong to the previous version until CI rebuilds them.
/usr/bin/perl -0pi -e 's/^  bottle do\n.*?^  end\n\n?//ms' "${formula}"

echo "Updated Formula/gauge.rb (sha256 ${checksum})"
echo "Commit and push it, then: brew install manuu-r/tap/gauge"
