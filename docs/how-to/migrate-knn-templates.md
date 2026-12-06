# Move stock k-NN templates to Lucene HNSW

On the stock cluster, save the JSON response from `POST /_index_template/_simulate_index/<target-index-name>`. This resolves component templates and precedence before translation. You can also supply a resolved create-index body containing settings, mappings and, optionally, aliases.

Run the report locally:

```shell
python scripts/knn-template-migration.py resolved.json > migration.json
```

Review `changes` and `blockers`. Exit 0 means the report contains a candidate create-index body. Exit 1 means at least one field needs manual work and the candidate is null. Exit 2 means the input could not be read or parsed as a resolved index body. The report checks vector migration rules. Validate the entire candidate against the target before applying it.

For example, a field with `"dimension": 128` and `"method": {"name": "hnsw", "space_type": "cosinesimil"}` gets `"engine": "lucene"`. The candidate preserves the dimension and metric. Review construction parameters and benchmark recall, scores and resource use before moving traffic. A field with a model, encoder, disk mode or compression needs a separate mapping choice. Declare vectors from dynamic templates or multi-fields as explicit properties before migration. Serverless currently refuses ingest that would create a vector field through a dynamic template.

1. Create a new target index with the candidate settings and mappings. Leave production aliases off the create request.
2. Reindex from the source. For separate deployments, use the migration tooling that can read the source and bulk-write the target. Freeze or reconcile writes while copying.
3. Compare document counts and representative top-k, filtered, and nested queries. Compare recall against exact results and measure cold and warm request cost before cutover.
4. Switch the read and write aliases with one alias update if both indices share a cluster. Across deployments, switch the client destination. Keep the previous index available. Reconcile writes accepted after the cutover before pointing writers back at the source.
