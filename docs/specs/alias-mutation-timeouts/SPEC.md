# Validate alias mutation timeouts

OpenSearch 3.10.0 reads the acknowledgement and cluster manager timeouts on alias mutations. Match the option order and typed errors for the named singular and plural routes and for the batch mutation route.

## Acceptance criteria

- AC-1: PUT, POST, and DELETE on the named alias routes validate `timeout` before the manager parameters. POST on `/_aliases` validates the manager parameters, then `timeout`, then the request body.
- AC-2: A malformed duration returns the stock illegal argument response with its numeric cause when present. Supplying both manager parameters returns the stock parse exception once the preferred parameter parses.
- AC-3: Time validation precedes descriptor reads, alias locks and object-store writes. A valid timeout leaves the existing named acknowledgement and compare-and-swap behavior intact.
