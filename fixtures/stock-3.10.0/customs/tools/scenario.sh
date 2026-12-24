#!/bin/bash
# Drives a stock node through every core custom it can write from REST.
H=localhost:9250
c() { echo ">> $1 $2"; curl -s -X "$1" "$H$2" -H 'content-type: application/json' ${3:+-d "$3"}; echo; sleep 1; }
c PUT /_snapshot/repo1 '{"type":"fs","settings":{"location":"/tmp/repo","compress":true}}'
c PUT /_snapshot/repo2 '{"type":"fs","settings":{"location":"/tmp/repo2"}}'
c PUT /_ingest/pipeline/p1 '{"description":"one","processors":[{"set":{"field":"a","value":"b"}}]}'
c PUT /_ingest/pipeline/p2 '{"processors":[{"lowercase":{"field":"m"}}]}'
c PUT /_ingest/pipeline/p1 '{"description":"one changed","processors":[{"set":{"field":"a","value":"c"}}]}'
c DELETE /_ingest/pipeline/p2
c PUT /_search/pipeline/sp1 '{"request_processors":[{"filter_query":{"query":{"term":{"v":"x"}}}}]}'
c PUT /_search/pipeline/sp2 '{"response_processors":[{"rename_field":{"field":"a","target_field":"b"}}]}'
c DELETE /_search/pipeline/sp1
c PUT /_scripts/s1 '{"script":{"lang":"painless","source":"doc[\"a\"].value * params.f"}}'
c PUT /_scripts/t1 '{"script":{"lang":"mustache","source":{"query":{"match":{"title":"{{q}}"}}}}}'
c DELETE /_scripts/s1
c PUT /_component_template/ct1 '{"template":{"settings":{"number_of_shards":1},"mappings":{"properties":{"@timestamp":{"type":"date"}}},"aliases":{"al":{}}},"version":3,"_meta":{"k":"v"}}'
c PUT /_component_template/ct2 '{"template":{"settings":{"number_of_replicas":0}}}'
c PUT /_index_template/it1 '{"index_patterns":["logs-*"],"composed_of":["ct1","ct2"],"priority":5,"version":2,"_meta":{"o":1},"data_stream":{}}'
c PUT /_index_template/it2 '{"index_patterns":["x-*"],"template":{"settings":{"refresh_interval":"5s"},"aliases":{"xa":{"filter":{"term":{"a":"b"}},"routing":"1"}}}}'
c PUT /_data_stream/logs-app
c POST /logs-app/_doc '{"@timestamp":"2026-01-01T00:00:00Z","m":"x"}'
c POST /logs-app/_rollover
c PUT /_data_stream/logs-two
c DELETE /_data_stream/logs-two
c PUT /_cluster/routing/awareness/zone/weights '{"weights":{"zone-a":"1","zone-b":"1","zone-c":"0"},"_version":-1}'
c PUT /_cluster/routing/awareness/zone/weights '{"weights":{"zone-a":"1","zone-b":"2","zone-c":"0"},"_version":0}'
c PUT /_cluster/decommission/awareness/zone/zone-c
c GET /_cluster/decommission/awareness/zone/_status
c PUT /_view/v1 '{"name":"v1","description":"d","targets":[{"indexPattern":"logs-*"}]}'
c PUT /idx '{"settings":{"number_of_shards":2,"number_of_replicas":0}}'
for i in $(seq 200); do echo "{\"index\":{}}"; echo "{\"a\":$i,\"t\":\"text $i\"}"; done > /tmp/bulk.json
curl -s -XPOST "$H/idx/_bulk?refresh=true" -H 'content-type: application/x-ndjson' --data-binary @/tmp/bulk.json >/dev/null
c PUT /_snapshot/repo1/snap1?wait_for_completion=true '{"indices":"idx","metadata":{"by":"rec"}}'
c PUT /_snapshot/repo1/snap2?wait_for_completion=true '{"indices":"idx"}'
c POST /_snapshot/repo1/snap1/_clone/snap3 '{"indices":"idx"}'
sleep 3
c DELETE /idx
c POST /_snapshot/repo1/snap1/_restore?wait_for_completion=true '{"indices":"idx","rename_pattern":"(.+)","rename_replacement":"r-$1"}'
c DELETE /_snapshot/repo1/snap2
c POST /_snapshot/repo1/_cleanup
c DELETE /_snapshot/repo2
c DELETE /r-idx
