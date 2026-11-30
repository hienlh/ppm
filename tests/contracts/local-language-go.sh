#!/bin/sh
set -eu
case "$GOBIN" in /scratch/rust/lsp-servers/bin|/scratch/reference/lsp-servers/bin) ;; *) exit 2;; esac
[ "$#" = 2 ] && [ "$1" = install ] && [ "$2" = golang.org/x/tools/gopls@latest ]
printf '#!/bin/sh\nexit 0\n' > "$GOBIN/gopls"
chmod 755 "$GOBIN/gopls"
