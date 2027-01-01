# Amazon Linux 2023. Variables above this line come from the approved stack.
set -euo pipefail
export AWS_DEFAULT_REGION=us-east-1
signal() {
  for i in {1..5}; do
    aws cloudformation signal-resource --stack-name "$stack" --logical-resource-id "$server" --unique-id bootstrap --status "$1" && return
    sleep 4
  done
  return 1
}
trap 'signal FAILURE' ERR
umask 077
dnf install -y docker jq
systemctl enable --now docker
mkdir -p /opt/manta/files
cd /opt/manta
aws s3 cp "s3://$bucket/$bundle.json" release.json --only-show-errors
echo "$bundle  release.json" | sha256sum -c -
jq -r '.[] | @tsv' release.json > files.tsv
while IFS= read -r entry; do
  name=$(cut -f1 <<<"$entry")
  mkdir -p -- "files/$(dirname -- "$name")"
  cut -f2 <<<"$entry" | base64 -d > "files/$name"
  chmod 644 "files/$name"
  if [[ $(cut -f3 <<<"$entry") == true ]]; then chmod 755 "files/$name"; fi
done < files.tsv
if [[ "$kind" == docker ]]; then
  docker build -t manta-app files
else
  chmod -R a+rX files
  printf 'FROM public.ecr.aws/docker/library/nginx:alpine\nCOPY . /usr/share/nginx/html/\n' > Staticfile
  docker build -t manta-app -f Staticfile files
fi
touch app.env
if [[ -n "$db" ]]; then
  dnf install -y postgresql15
  secret() { aws secretsmanager get-secret-value --secret-id "$1" --query SecretString --output text; }
  export PGHOST="$db" PGUSER=mantaadmin PGDATABASE=postgres PGSSLMODE=require
  export PGPASSWORD
  PGPASSWORD=$(secret "$admin")
  password=$(secret "$usersecret")
  [[ "$password" =~ ^[A-Za-z0-9]{32}$ ]]
  psql -X -v ON_ERROR_STOP=1 <<SQL
SELECT 'CREATE USER manta' WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'manta') \gexec
GRANT manta TO mantaadmin;
ALTER ROLE manta LOGIN PASSWORD '$password';
SELECT 'CREATE DATABASE manta OWNER manta' WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = 'manta') \gexec
SQL
  unset PGPASSWORD
  printf 'DATABASE_URL=postgresql://manta:%s@%s:5432/manta?sslmode=require\n' "$password" "$db" > app.env
  unset password
fi
docker run -d --restart always --name manta --security-opt no-new-privileges --pids-limit 512 --env-file app.env -p "80:$port" manta-app
cat > /usr/local/bin/manta-check <<CHECK
#!/bin/bash
for i in 1 2 3; do
  curl -fsS --max-time 4 'http://127.0.0.1$probe' >/dev/null && exit 0
  sleep 3
done
docker restart manta
CHECK
chmod 700 /usr/local/bin/manta-check
cat > /etc/systemd/system/manta-check.service <<'UNIT'
[Unit]
After=docker.service
Requires=docker.service
[Service]
Type=oneshot
ExecStart=/usr/local/bin/manta-check
UNIT
cat > /etc/systemd/system/manta-check.timer <<'TIMER'
[Timer]
OnBootSec=90
OnUnitInactiveSec=60
[Install]
WantedBy=timers.target
TIMER
systemctl daemon-reload
for i in {1..40}; do
  if curl -fsS --max-time 4 "http://127.0.0.1$probe" >/dev/null; then
    systemctl enable --now manta-check.timer
    signal SUCCESS
    exit 0
  fi
  sleep 3
done
false
