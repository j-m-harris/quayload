#!/bin/sh
# Prints the release notes for a tag such as v1.2.3, from CHANGELOG.md. A test version such as v1.2.3-alpha.1 uses the
# section for 1.2.3.
set -eu
cd "$(dirname "$0")/.."
version=${1#v}
section=$(awk -v wanted="${version%%-*}" '/^## / { found = ($2 == wanted); next } found' CHANGELOG.md)
if [ -z "$section" ]; then
    echo "CHANGELOG.md has no section for ${version%%-*}" >&2
    exit 1
fi
case "$version" in
*-*) printf 'This is a test version.\n\n' ;;
esac
cat <<END
$section

**To install on Linux:** download the AppImage, make it executable and run it.
**To install on Windows:** download the zip, extract it and run \`QuayLoad.exe\`.

The [README](https://github.com/j-m-harris/quayload#install) has the requirements, and how to check a download.
END
