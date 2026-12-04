-- Count a scan's discovered files from an index alone: the end of discovery
-- joins each inventory row to its scope by these columns, and reading every
-- wide row for them outlasts the write's time budget on a large library.
CREATE INDEX idx_scan_inventory_scope ON library_scan_inventory(
    run_id, root_id, scope_relative_path, discovery_generation
);

PRAGMA user_version = 203;
