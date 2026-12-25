#!/bin/sh
# Engine wrapper for slicenv-web-server: Bambu Studio from Flatpak, with the job scratch dir mounted.
exec flatpak run --filesystem="${SLICENV_WEB_SCRATCH:-/tmp/slicenv-web-work}" --command=/app/bin/bambu-studio com.bambulab.BambuStudio "$@"
