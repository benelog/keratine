#!/usr/bin/env bash
# Rolls example-todo out on a kind cluster under load and counts the requests that failed, once for each drain given.
#
#   tools/rollout/run.sh TODO_BINARY [DRAIN...]      # e.g. bazel-bin/example-todo/todo 0 15 0 15
#
# It needs docker, kind and kubectl on PATH, makes the cluster keratine-rollout if it isn't there, and leaves it up;
# `kind delete cluster --name keratine-rollout` removes it. The logs of each run go to $OUT (a new temporary folder).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
binary=$1
shift
[ $# -gt 0 ] && drains=("$@") || drains=(0 15)
out=${OUT:-$(mktemp -d)}
cluster=keratine-rollout
threads=${THREADS:-20}

if ! kind get clusters | grep -qx "$cluster"; then
    kind create cluster --config "$here/kind.yaml" --wait 120s
fi
kubectl config use-context "kind-$cluster" >/dev/null

image_dir=$(mktemp -d)
cp "$binary" "$image_dir/todo"
docker build -q -t keratine/todo:rollout -f "$here/Dockerfile" "$image_dir" >/dev/null
rm -rf "$image_dir"
kind load docker-image keratine/todo:rollout --name "$cluster" >/dev/null

node=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$cluster-control-plane")
echo "node $node, kubectl $(kubectl version -o json | python3 -c 'import json,sys; print(json.load(sys.stdin)["serverVersion"]["gitVersion"])'),"\
     "kube-proxy $(kubectl -n kube-system get configmap kube-proxy -o jsonpath='{.data.config\.conf}' | awk '/^mode:/ {print $2}')"
echo "logs in $out"

for drain in "${drains[@]}"; do
    sed "s/\"DRAIN\"/\"$drain\"/" "$here/todo.yaml" | kubectl apply -f - >/dev/null
    kubectl rollout status deployment/todo --timeout 180s >/dev/null
    # Settled: pods from an earlier run may still be draining.
    while [ "$(kubectl get pods -l app=todo --no-headers | wc -l)" -ne 3 ]; do sleep 1; done
    run="$out/drain-$drain-$(date +%H%M%S)"
    mkdir -p "$run"
    kubectl logs -f -l app=todo --prefix --max-log-requests 10 --tail -1 > "$run/pods.log" 2>&1 &
    logs=$!
    python3 "$here/load.py" "$node:30080" /api/todos 75 "$threads" > "$run/load.txt" &
    load=$!
    sleep 10
    echo "$(date +%H:%M:%S) rollout restart" > "$run/rollout.txt"
    kubectl rollout restart deployment/todo >/dev/null
    kubectl rollout status deployment/todo --timeout 180s >/dev/null
    echo "$(date +%H:%M:%S) rollout done" >> "$run/rollout.txt"
    wait "$load"
    kill "$logs" 2>/dev/null || true
    echo "drain $drain: $(tail -1 "$run/load.txt")"
done
