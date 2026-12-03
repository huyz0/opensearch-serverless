#!/usr/bin/env bash
# Runs the Kubernetes membership provider against a real API server: a k3s
# cluster in Docker, the provider over TLS with a service-account token, the
# EndpointSlice changes measured (crates/node/tests/membership_k8s_real.rs).
# Needs docker and kubectl. Not part of the gate: nothing else needs Docker.
set -euo pipefail
cd "$(dirname "$0")/.."

name="oss-k3s-$$"
dir="$(mktemp -d)"
cleanup() { docker rm -f "$name" >/dev/null 2>&1 || true; rm -rf "$dir"; }
trap cleanup EXIT

docker run -d --name "$name" --privileged -p 127.0.0.1:6443:6443 \
  rancher/k3s:v1.30.5-k3s1 server --disable traefik --disable metrics-server --disable servicelb >/dev/null
for _ in $(seq 1 90); do
  docker exec "$name" kubectl get nodes 2>/dev/null | grep -q ' Ready' && break
  sleep 2
done
docker exec "$name" kubectl get nodes | grep -q ' Ready'
# A Ready node does not mean the controller has made the default service
# account yet; creating the binding and token before then fails.
for _ in $(seq 1 60); do
  docker exec "$name" kubectl get serviceaccount default -n default >/dev/null 2>&1 && break
  sleep 2
done
docker exec "$name" kubectl get serviceaccount default -n default >/dev/null

docker exec "$name" kubectl create clusterrolebinding oss-test \
  --clusterrole=cluster-admin --serviceaccount=default:default >/dev/null
docker exec "$name" kubectl create token default -n default --duration=2h >"$dir/token"
docker exec "$name" cat /var/lib/rancher/k3s/server/tls/server-ca.crt >"$dir/ca"
docker cp "$name:/etc/rancher/k3s/k3s.yaml" "$dir/kubeconfig" >/dev/null

KUBECONFIG="$dir/kubeconfig" \
OSS_K8S_API=https://127.0.0.1:6443 \
OSS_K8S_TOKEN_FILE="$dir/token" \
OSS_K8S_CA_FILE="$dir/ca" \
  cargo test --locked -p oss-node --features kubernetes --test membership_k8s_real -- --nocapture
