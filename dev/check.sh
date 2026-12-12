#!/usr/bin/env bash
# Checks that every store in dev/compose.yaml is up, seeded and reachable.
# Exits 1 if any check fails.
#   dev/check.sh                 podman
#   ENGINE=docker dev/check.sh   docker
set -u
engine=${ENGINE:-podman}
export MSYS_NO_PATHCONV=1 # stops Git Bash from rewriting the container paths below
failed=0

# expect <label> <want> <command...> compares the command's trimmed output with <want>.
expect() {
  local label=$1 want=$2 got
  shift 2
  got=$("$@" 2>&1 | tr -d '\r' | sed -e 's/[[:space:]]*$//')
  if [ "$got" = "$want" ]; then
    printf 'ok    %s\n' "$label"
  else
    printf 'FAIL  %s: want [%s], got [%s]\n' "$label" "$want" "$got"
    failed=1
  fi
}

ex() { "$engine" exec "krust-dev-$1-1" "${@:2}"; }
host_port() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null && echo open; }
pg() { ex "$1" psql -U krust -d krust -tAc "$2"; }
maria() { ex mariadb mariadb -ukrust -pkrust-dev krust -NBe "$1"; }

expect "postgres  host port 15432" open host_port 15432
expect "postgres  big_table rows" 1000000 pg postgres "select count(*) from big_table"
expect "postgres  type_matrix max bigint" 9223372036854775807 pg postgres "select c_bigint from type_matrix where id = 2"
expect "mariadb   host port 13306" open host_port 13306
expect "mariadb   big_table rows" 1000000 maria "select count(*) from big_table"
expect "mariadb   type_matrix max bigint" 9223372036854775807 maria "select c_bigint from type_matrix where id = 2"
expect "redis     host port 16379" open host_port 16379
expect "redis     ping with password" PONG ex redis redis-cli -a krust-dev --no-auth-warning ping
expect "minio     live on host port 19000" 200 curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:19000/minio/health/live
expect "bastion   host port 12222" open host_port 12222
expect "bastion   allows TCP forwarding" "allowtcpforwarding yes" sh -c "$engine exec krust-dev-bastion-1 /usr/sbin/sshd -T | grep '^allowtcpforwarding '"
expect "bastion   reaches pg_private:5432" reachable sh -c "$engine exec krust-dev-bastion-1 nc -z -w 3 pg_private 5432 && echo reachable"
expect "pg_private type_matrix rows" 3 pg pg_private "select count(*) from type_matrix"
expect "pg_private unreachable from the public network" unreachable ex postgres sh -c "pg_isready -q -h pg_private -t 3 || echo unreachable"

exit $failed
