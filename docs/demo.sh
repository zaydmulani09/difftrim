#!/bin/bash
cd "${DEMO_REPO:-/tmp/difftrim-demo}"
export GOTOOLCHAIN=local
p() {
  printf '\033[1;32m$\033[0m '
  for ((i = 0; i < ${#1}; i++)); do printf '%s' "${1:i:1}"; sleep 0.02; done
  printf '\n'
  sleep 0.5
  eval "$1"
  sleep 2
}
clear
p "git diff --shortstat main feature"
p "go test -count=1 -skip TestFailGen ./... 2>&1 | grep -c -- '--- FAIL'"
p "difftrim --base main --head feature -j 4 --split --match 'FAIL: TestExactArgs' -- go test -count=1 -skip TestFailGen ./..."
p "git diff --shortstat main difftrim/rest"
p "git checkout -q difftrim/rest && go test -count=1 -skip TestFailGen ./...; git checkout -q feature"
sleep 2
