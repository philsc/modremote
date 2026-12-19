#!/usr/bin/env bash
# Fails if the Windows build imports from msvcrt.dll as well as from the
# UCRT. The MinGW start-up code is built for the UCRT; when setvbuf, free and
# the like come from msvcrt.dll instead, they get the UCRT's FILE structures,
# and the program crashes before main() whenever it starts without standard
# handles, as from a Scheduled Task.
set -euo pipefail

readobj="$1"
exe="$2"

dlls="$("$readobj" --coff-imports "$exe" | sed -n 's/^ *Name: //p' | tr 'A-Z' 'a-z')"

if ! grep -q '^api-ms-win-crt-' <<<"$dlls"; then
    echo "$exe imports nothing from the UCRT; is it the Windows build?" >&2
    echo "$dlls" >&2
    exit 1
fi
if grep -q '^msvcrt\.dll$' <<<"$dlls"; then
    echo "$exe imports these from msvcrt.dll as well as from the UCRT:" >&2
    "$readobj" --coff-imports "$exe" |
        awk '/Name:/ { dll = tolower($2) } /Symbol:/ && dll == "msvcrt.dll" { print "  " $2 }' >&2
    exit 1
fi
