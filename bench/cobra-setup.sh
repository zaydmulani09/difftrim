#!/bin/sh
set -e
dir=${1:-/tmp/difftrim-cobra}
rm -rf "$dir"
git clone -q https://github.com/spf13/cobra.git "$dir"
cd "$dir"
git config user.name dev
git config user.email dev@example.com
git config advice.detachedHead false
git checkout -q -B main v1.9.0
git checkout -q -b feature
git read-tree -u --reset v1.10.0
sed -i '96s/if len(args) != n {/if len(args) < n {/' args.go
git commit -q -am "completion, flag and docs updates"
echo "$dir: $(git diff --shortstat main feature)"
