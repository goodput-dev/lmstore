#!/bin/bash
# LMQL S3 Backup Script
#
# Creates a point-in-time backup of LMQL data to a backup S3 bucket.
# Supports cross-region replication for disaster recovery.
#
# Usage:
#   ./backup-s3.sh                    # Backup to default location
#   ./backup-s3.sh --bucket my-backup # Backup to specific bucket
#
# Environment variables:
#   LMQL_S3_BUCKET          - Source S3 bucket
#   LMQL_BACKUP_BUCKET      - Destination backup bucket
#   LMQL_BACKUP_REGION      - Destination region (for cross-region)
#   AWS_PROFILE             - AWS profile to use

set -euo pipefail

# Configuration
SOURCE_BUCKET="${LMQL_S3_BUCKET:-lmql-data}"
BACKUP_BUCKET="${LMQL_BACKUP_BUCKET:-lmql-backup}"
BACKUP_REGION="${LMQL_BACKUP_REGION:-}"
TIMESTAMP=$(date +%Y%m%d-%H%M%S)
BACKUP_PREFIX="backups/${TIMESTAMP}"

# Parse arguments
while [[ $# -gt 0 ]]; do
    case $1 in
        --bucket)
            BACKUP_BUCKET="$2"
            shift 2
            ;;
        --region)
            BACKUP_REGION="$2"
            shift 2
            ;;
        --prefix)
            BACKUP_PREFIX="$2"
            shift 2
            ;;
        --help)
            echo "Usage: $0 [--bucket BUCKET] [--region REGION] [--prefix PREFIX]"
            exit 0
            ;;
        *)
            echo "Unknown option: $1"
            exit 1
            ;;
    esac
done

# Build AWS CLI options
AWS_OPTS=""
if [[ -n "$BACKUP_REGION" ]]; then
    AWS_OPTS="--region $BACKUP_REGION"
fi

echo "=== LMQL S3 Backup ==="
echo "Source:      s3://${SOURCE_BUCKET}"
echo "Destination: s3://${BACKUP_BUCKET}/${BACKUP_PREFIX}"
echo "Timestamp:   ${TIMESTAMP}"
echo ""

# Create backup bucket if it doesn't exist
echo "[1/4] Checking backup bucket..."
if ! aws s3api head-bucket --bucket "$BACKUP_BUCKET" $AWS_OPTS 2>/dev/null; then
    echo "Creating backup bucket: ${BACKUP_BUCKET}"
    aws s3api create-bucket --bucket "$BACKUP_BUCKET" $AWS_OPTS \
        --create-bucket-configuration LocationConstraint="${BACKUP_REGION:-$(aws configure get region)}"
fi

# Sync segments (cold data)
echo "[2/4] Backing up segments..."
aws s3 sync "s3://${SOURCE_BUCKET}/segments/" "s3://${BACKUP_BUCKET}/${BACKUP_PREFIX}/segments/" \
    $AWS_OPTS \
    --storage-class STANDARD_IA \
    --only-show-errors

# Sync WAL files (hot data)
echo "[3/4] Backing up WAL files..."
aws s3 sync "s3://${SOURCE_BUCKET}/hot-wal/" "s3://${BACKUP_BUCKET}/${BACKUP_PREFIX}/hot-wal/" \
    $AWS_OPTS \
    --only-show-errors

# Create backup manifest
echo "[4/4] Creating backup manifest..."
MANIFEST=$(cat <<EOF
{
  "timestamp": "${TIMESTAMP}",
  "source_bucket": "${SOURCE_BUCKET}",
  "backup_bucket": "${BACKUP_BUCKET}",
  "backup_prefix": "${BACKUP_PREFIX}",
  "segments_count": $(aws s3 ls "s3://${BACKUP_BUCKET}/${BACKUP_PREFIX}/segments/" --recursive | wc -l),
  "wal_count": $(aws s3 ls "s3://${BACKUP_BUCKET}/${BACKUP_PREFIX}/hot-wal/" --recursive 2>/dev/null | wc -l || echo 0),
  "created_at": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}
EOF
)

echo "$MANIFEST" | aws s3 cp - "s3://${BACKUP_BUCKET}/${BACKUP_PREFIX}/manifest.json" $AWS_OPTS

echo ""
echo "=== Backup Complete ==="
echo "Manifest: s3://${BACKUP_BUCKET}/${BACKUP_PREFIX}/manifest.json"
echo ""
echo "To restore, run:"
echo "  ./restore-s3.sh --backup s3://${BACKUP_BUCKET}/${BACKUP_PREFIX}"
