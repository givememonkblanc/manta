# Managed AWS deployments

Manta's Rust CLI drives AWS CLI v2 with a named profile. This opt-in path targets
us-east-1. The local and SSH commands are unchanged. No AWS key is stored in the
repository or passed to the renderer. Use a dedicated AWS account and a current
[AWS CLI](https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sign-in.html).
Use an existing profile or sign in with `aws login --profile manta` and complete
the AWS browser flow. SSO users can use `aws sso login --profile manta`.

## Before approving

AWS bills for the NAT gateway, public IP, EC2, storage, traffic and optional
PostgreSQL, secrets and retained resources even when the IDE is closed. Set a
budget and check region, quotas and organization policies first. This creates
IAM roles. The deploying principal needs CloudFormation, IAM role creation and
pass-role, EC2/VPC, SSM public AMI parameter, S3, CloudFront, and, if selected,
Route 53, ACM, RDS and Secrets Manager permissions. Use trusted Dockerfiles
and verify every release file. A Docker build sends tracked files, including
files excluded by Docker's own ignore rules. Static builds include ignored files
under the selected directory. The existing release limits and path checks apply.

## Deploy

Run in a Git worktree with at least one commit. The IDE also checks the delivery gates.

```sh
manta aws connect --profile manta
# Set ACCOUNT to the returned identity. Leave the domain unset for a CloudFront URL.
manta aws plan --profile manta --account "$ACCOUNT" --name tasks --folder dist
# Review the file list and billable infrastructure. Copy the digest into DIGEST.
manta aws apply --profile manta --account "$ACCOUNT" --name tasks --folder dist --approve "$DIGEST"
manta aws status --profile manta --account "$ACCOUNT" --name tasks
```

For an API use `--kind docker --internal 8080 --probe /health --postgres`
on both plan and apply. Listen on all interfaces inside the container.
For a custom hostname add `--domain tasks.example.org` to both commands.
An existing, publicly delegated Route 53 zone in the same account is required.
Conflicting records stop planning. Manta creates the alias and requests DNS
validation for the certificate. A new domain registration is outside this flow.
Choose the database and domain at first deploy. Changes to those choices need
a new service name. `manta aws example` prints a non-deployable sample template
offline with placeholder resource identifiers.

CloudFormation creates a private versioned artifact bucket, then the web stack.
The private EC2 instance has outbound connectivity via NAT. CloudFront redirects
HTTP to HTTPS, terminates TLS and connects over HTTP through a private VPC origin.
IAM allows the server to read its artifacts, signal bootstrap and read its own
database secrets. Docker starts on boot. A systemd timer checks the local health
path and restarts the app after three misses. A new server must signal readiness
before CloudFormation can complete the rollout. Check the stack status and URL
after submission. CREATE_COMPLETE and UPDATE_COMPLETE refer to the stack, not
a live browser probe. Inspect CloudFormation events for failures. A failed first
stack in ROLLBACK_COMPLETE requires manual cleanup before a retry.

## PostgreSQL

This provisions a new private single-instance RDS PostgreSQL database and
supplies the app with DATABASE_URL. Existing databases are not imported.
Automated backups are retained for seven days. Status lists available automated
and manual snapshots. To take a manual backup, set DB to the reported database
ID. Set SNAP to an available snapshot ID and RESTORE to the restore-plan digest.

```sh
manta aws backup --profile manta --account "$ACCOUNT" --name tasks --approve "$DB"
manta aws restore-plan --profile manta --account "$ACCOUNT" --name tasks --backup-id "$SNAP"
manta aws restore --profile manta --account "$ACCOUNT" --name tasks --backup-id "$SNAP" --approve "$RESTORE"
```

Pause writes before restoring. Changes after the selected snapshot will not
be visible in the restored database. The stack creates a replacement DB and
redeploys the same artifact. The previous DB remains billable. Verify application
data before decommissioning it. This is snapshot recovery, not replication.
Do not rotate the generated secrets outside the stack without synchronizing
PostgreSQL credentials.

## Cleanup

Use CloudFormation in the same account and region. Inspect retained database
instances and take a final verified backup before deleting any production data.
Retained instances can block subnet or security group deletion. Remove the web
stack and resolve retained dependencies, then remove the files stack. S3
versions, retained DB instances, secrets, and manual snapshots require separate
cleanup. Manta does not automatically delete these resources.
