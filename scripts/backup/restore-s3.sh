#!/bin/bash
# LMQL S3 Restore Script
#
# Restores LMQL data from a backup to a target bucket.
# Can restore to the same cluster or a new cluster.
#
# Usage:
#   ./restore-s3.sh --backup s3://bucket/backups/20240101-120000
#   ./restore-s3.sh --backup s3://bucket/backups/20240101-120000 --target new-bucket
#
# Environment variables:
#   LMQL_S3_BUCKET  - Target S3 bucket (default: original source)
#   AWS_PROFILE     - AWS profile to use

set -euo pipefail

# Configuration
BACKUP_PATH=""
TARGET_BUCKET="${LMQL_S3_BUCKET:-}"
DRY_RUN=false
SKIP_WAL=false

# Parse arguments
while [[ $# -gt 0 ]]; do
    case $1 in
        --backup)
            BACKUP_PATH="$2"
            shift 2
            ;;
        --target)
            TARGET_BUCKET="$2"
            shift 2
            ;;
        --dry-run)
            DRY_RUN=true
            shift
            ;;
        --skip-wal)
            SKIP_WAL=true
            shift
            ;;
        --help)
            echo "Usage: $0 --backup S3_PATH [--target BUCKET] [--dry-run] [--skip-wal]"
            echo ""
            echo "Options:"
            echo "  --backup S3_PATH   S3 path to backup (e.g., s3://bucket/backups/20240101)"
            echo "  --target BUCKET    Target bucket to restore to (default: original)"
            echo "  --dry-run          Show what would be restored without doing it"
            echo "  --skip-wal         Skip WAL files (restore segments only)"
            exit 0
            ;;
        *)
            echo "Unknown option: $1"
            exit 1
            ;;
    esac
done

# Validate backup path
if [[ -z "$BACKUP_PATH" ]]; then
    echo "Error: --backup is required"
    exit 1
fi

# Extract bucket and prefix from S3 path
BACKUP_BUCKET=$(echo "$BACKUP_PATH" | sed 's|s3://||' | cut -d'/' -f1)
BACKUP_PREFIX=$(echo "$BACKUP_PATH" | sed 's|s3://[^/]*/||')

# Read manifest
echo "=== LMQL S3 Restore ==="
echo "Backup: ${BACKUP_PATH}"
echo ""

echo "[1/5] Reading backup manifest..."
MANIFEST=$(aws s3 cp "${BACKUP_PATH}/manifest.json" -)
echo "$MANIFEST" | jq .

# Get original source bucket from manifest if target not specified
if [[ -z "$TARGET_BUCKET" ]]; then
    TARGET_BUCKET=$(echo "$MANIFEST" | jq -r '.source_bucket')
fi

echo ""
echo "Restoring to: s3://${TARGET_BUCKET}"
echo ""

if [[ "$DRY_RUN" == "true" ]]; then
    echo "[DRY RUN MODE - No changes will be made]"
    echo ""
fi

# Confirm restore
read -p "This will overwrite data in s3://${TARGET_BUCKET}. Continue? [y/N] " -n 1 -r
echo
if [[ ! $REPLY =~ ^[Yy]$ ]]; then
    echo "Restore cancelled."
    exit 0
fi

# Build sync options
SYNC_OPTS=""
if [[ "$DRY_RUN" == "true" ]]; then
    SYNC_OPTS="--dryrun"
fi

# Stop LMQL server recommendation
echo ""
echo "[2/5] Pre-restore checks..."
echo "WARNING: It is recommended to stop LMQL servers before restoring."
echo "         Running servers may have inconsistent state after restore."
echo ""
read -p "Press Enter to continue..."

# Restore segments
echo "[3/5] Restoring segments..."
aws s3 sync "${BACKUP_PATH}/segments/" "s3://${TARGET_BUCKET}/segments/" \
    $SYNC_OPTS \
    --only-show-errors

# Restore WAL files (optional)
if [[ "$SKIP_WAL" == "false" ]]; then
    echo "[4/5] Restoring WAL files..."
    aws s3 sync "${BACKUP_PATH}/hot-wal/" "s3://${TARGET_BUCKET}/hot-wal/" \
        $SYNC_OPTS \
        --only-show-errors 2>/dev/null || echo "No WAL files to restore"
else
    echo "[4/5] Skipping WAL files (--skip-wal specified)"
fi

# Verify restore
echo "[5/5] Verifying restore..."
SEGMENT_COUNT=$(aws s3 ls "s3://${TARGET_BUCKET}/segments/" --recursive | wc -l)
WAL_COUNT=$(aws s3 ls "s3://${TARGET_BUCKET}/hot-wal/" --recursive 2>/dev/null | wc -l || echo 0)

echo ""
echo "=== Restore Complete ==="
echo "Target:   s3://${TARGET_BUCKET}"
echo "Segments: ${SEGMENT_COUNT} files"
echo "WAL:      ${WAL_COUNT} files"
echo ""
echo "Next steps:"
echo "1. Start LMQL server pointing to s3://${TARGET_BUCKET}"
echo "2. Verify data integrity with a test query"
echo "3. Monitor logs for any recovery errors"
