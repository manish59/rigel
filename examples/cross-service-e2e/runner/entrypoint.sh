#!/bin/sh
# ShopKit test runner: runs Rigel inside the compose network (environment `docker`).
#   e2e                  the end-to-end suite (default)
#   fake-data [N] [SEED] N iterations of the fake-data generators (default 25, seed 42)
#   load [browse|checkout]  a saved load profile (default browse)
#   rigel ...            any rigel command
set -eu
mode="${1:-e2e}"
[ $# -gt 0 ] && shift
mkdir -p /reports
# The app sends mail to rigel-runner:2525; the catcher binds every interface of this
# container only (it is not published to the host).
capture="--capture --smtp 0.0.0.0:2525 --http 0.0.0.0:8025 --allow-remote"
case "$mode" in
  e2e)
    exec rigel run /project/collections/e2e -e docker --trust $capture \
      --timeout-script 30000 \
      --reporters cli --reporters html --reporters junit --reporters json \
      --report-html /reports/e2e.html --report-junit /reports/e2e.xml \
      --report-json /reports/e2e.json "$@"
    ;;
  fake-data)
    n="${1:-25}"; seed="${2:-42}"
    [ $# -gt 0 ] && shift; [ $# -gt 0 ] && shift
    exec rigel run /project/collections/fake-data -e docker --trust $capture \
      --timeout-script 30000 -n "$n" --seed "$seed" \
      --reporters cli --reporters html --report-html /reports/fake-data.html "$@"
    ;;
  load)
    profile="${1:-browse}"
    [ $# -gt 0 ] && shift
    exec rigel load /project/collections/load -e docker --profile "$profile" --yes \
      --out "/reports/load-$profile.json" --html "/reports/load-$profile.html" "$@"
    ;;
  rigel)
    exec rigel "$@"
    ;;
  *)
    echo "usage: e2e | fake-data [N] [SEED] | load [browse|checkout] | rigel <args>" >&2
    exit 2
    ;;
esac
