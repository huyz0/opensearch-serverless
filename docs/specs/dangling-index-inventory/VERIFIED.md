# Verification

- AC-1: `dangling_inventory_reports_the_live_node_count_without_store_access` checks the complete JSON envelope for two live nodes and measures zero object-store operations. A stock node returned the same envelope with one node and an empty inventory.
- AC-2: `dangling_inventory_reports_the_live_node_count_without_store_access` checks exact rejection of an unknown timeout and 503 for missing membership.
- AC-3: `dangling_inventory_maps_to_the_stock_cluster_action` checks the concrete GET action in the router's authorization table.
- AC-4: `dangling_route_is_reserved_before_plugins_and_mounts_with_membership` installs a plugin that claims the path and then mounts the stock handler. `live_count_uses_cached_leases_and_counts_the_local_lease_once` covers an unrefreshed local lease, a lease already in the snapshot, expiry, late renewal and zero store calls. Reader-only and writer-only role checks passed with the late reservation behind the writer feature.
