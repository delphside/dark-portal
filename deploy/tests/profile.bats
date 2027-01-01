#!/usr/bin/env bats
# `app-profile.toml`'s Turpin keys, the build files and the units, against what
# docs/5.3.7 *The profile* and *The host files* say.

bats_require_minimum_version 1.5.0

setup() {
    root="$BATS_TEST_DIRNAME/../.."
}

# profile EXPRESSION: a Python expression over `p`, the parsed profile.
profile() {
    python3 -c '
import sys, tomllib
with open(sys.argv[1], "rb") as f:
    p = tomllib.load(f)
print(eval(sys.argv[2]))' "$root/app-profile.toml" "$1"
}

@test "the workload is jobs: its timers start containers that run to completion" {
    [ "$(profile 'p["turpin"]["workload"]')" = jobs ]
}

@test "the registry repositories, the one image that carries the payload and the logins" {
    [ "$(profile 'p["turpin"]["candidates"]')" = dark-portal/candidates ]
    [ "$(profile 'p["turpin"]["releases"]')" = dark-portal/releases ]
    [ "$(profile 'p["turpin"]["images"]')" = "['dp']" ]
    [ "$(profile 'p["turpin"]["payload_image"]')" = dp ]
    [ "$(profile 'p["turpin"]["login"]')" = docker-config ]
    [ "$(profile 'p["turpin"]["build"]["login"]')" = oci-instance-principal ]
    [ "$(profile 'p["turpin"]["release"]["copy_login"]')" = oci-api-key ]
}

@test "the build and the copy run on the non-production VM, the copy as its own user" {
    [ "$(profile 'p["turpin"]["build"]["on"]')" = "$(profile 'p["hosts"]["nonprod"]["ssh"]')" ]
    [ "$(profile 'p["turpin"]["release"]["copy_on"]')" != "$(profile 'p["turpin"]["build"]["on"]')" ]
}

@test "the fallback says no job runs until a deploy succeeds, and points at 5.3.3's After a failed first deploy" {
    fallback=$(profile 'p["turpin"]["fallback"]')
    [[ "$fallback" == *"There is no earlier deploy to go back to."* ]]
    [[ "$fallback" == *"No job runs until a deploy succeeds"* ]]
    [[ "$fallback" == *"After a failed first deploy"* ]]
    [[ "$fallback" == *"Bronze is untouched."* ]]
}

@test "E4 and E5 are test environments and E6 the rehearsal, each with host files, on the non-production VM" {
    for env in e4 e5; do
        [ "$(profile "p['environments']['$env']['role']")" = test ]
    done
    [ "$(profile "p['environments']['e6']['role']")" = rehearsal ]
    for env in e4 e5 e6; do
        [ "$(profile "p['environments']['$env']['host_files']")" = True ]
        [ "$(profile "p['environments']['$env']['login']")" = oci-instance-principal ]
        [ "$(profile "p['environments']['$env']['ssh']")" = "$(profile 'p["hosts"]["nonprod"]["ssh"]')" ]
    done
}

@test "production is the production role, pulls with its VM's identity and takes its host from [hosts.production]" {
    [ "$(profile 'p["environments"]["production"]["role"]')" = production ]
    [ "$(profile 'p["environments"]["production"]["login"]')" = oci-instance-principal ]
    [ "$(profile '"ssh" in p["environments"]["production"]')" = False ]
    [ "$(profile 'p["hosts"]["production"]["ssh"]')" != "" ]
}

@test "a release refuses without the five hooks, overrides only the milestone and tags with v" {
    [ "$(profile 'p["release"]["required_hooks"]')" = "['pre-deploy', 'save-state', 'migrate', 'smoke', 'restore-state']" ]
    [ "$(profile 'p["release"]["overridable"]')" = "['milestone']" ]
    [ "$(profile 'p["release"]["tag_prefix"]')" = v ]
}

@test "the release gates on the Rust workflow's arm64 job, which runs the bats suites" {
    [ "$(profile 'p["release"]["required_checks"]')" = "['ubuntu-24.04-arm']" ]
    grep -q 'os: \[ubuntu-24.04-arm\]' "$root/.github/workflows/rust.yml"
    grep -q 'bats deploy/tests' "$root/.github/workflows/rust.yml"
    grep -q 'shellcheck' "$root/.github/workflows/rust.yml"
    [ ! -e "$root/.github/workflows/dp-run.yml" ]
}

@test "a commit is judged by the run of its push to main, which the board's own reader accepts" {
    [ "$(profile 'p["release"]["verdict"]')" = "{'source': 'actions', 'event': 'push', 'branches': ['main']}" ]
    grep -A1 '^  push:' "$root/.github/workflows/rust.yml" | grep -q 'branches: \[main\]'
    cd "$root"
    run python3 -c '
import sys
sys.path.insert(0, "programme/scripts")
from board import verdict
print(verdict.source())'
    [ "$status" -eq 0 ]
    [ "$output" = "{'source': 'actions', 'event': 'push', 'branches': ['main']}" ]
}

@test "a settled issue is announced by the tag's prefix, and no environment names a lock" {
    [ "$(profile 'p["release"]["announcement"]')" = "Released in v" ]
    [ "$(profile 'p["release"]["deploy_marker"]')" = "[turpin]" ]
    [ "$(profile '[n for n, e in p["environments"].items() if "lock" in e]')" = "[]" ]
}

@test "the image carries the payload" {
    [ "$(profile 'p["ships"]["carries_payload"]')" = True ]
}

@test "the host files are the scripts and the units, each environment's own, named by {env}, and the host's own files staged in each environment's host folder" {
    expected="deploy/dp-run|/usr/local/libexec/dp/{env}/dp-run|0755|False
deploy/dp-adhoc|/usr/local/libexec/dp/{env}/dp-adhoc|0755|False"
    for job in hourly daily probe; do
        expected+=$'\n'"deploy/systemd/dp-$job@.service|/etc/systemd/system/dp-$job@{env}.service|0644|False"
        expected+=$'\n'"deploy/systemd/dp-$job@.timer|/etc/systemd/system/dp-$job@{env}.timer|0644|True"
    done
    for file in dp-host-install:0755 dp-memory-sample:0755; do
        expected+=$'\n'"deploy/${file%:*}|/usr/local/libexec/dp/{env}/host/${file%:*}|${file#*:}|False"
    done
    for file in dp.slice dptest.slice dp-memory-sample.service dp-memory-sample.timer \
        hosts/production/dp.slice.d/bounds.conf hosts/non-production/dp.slice.d/bounds.conf \
        hosts/non-production/dpbuild.slice; do
        expected+=$'\n'"deploy/systemd/$file|/usr/local/libexec/dp/{env}/host/systemd/$file|0644|False"
    done
    found=$(profile '"\n".join(f["src"] + "|" + f["dest"] + "|" + f.get("mode", "0644") + "|" + str(f.get("enable", False)) for f in p["turpin"]["host_files"])')
    [ "$(echo "$found" | sort)" = "$(echo "$expected" | sort)" ]
}

@test "every host file's source is a file, and every dest names {env} once" {
    for src in $(profile '" ".join(f["src"] for f in p["turpin"]["host_files"])'); do
        [ -f "$root/$src" ] || { echo "$src"; return 1; }
    done
    for dest in $(profile '" ".join(f["dest"] for f in p["turpin"]["host_files"])'); do
        [ "$(grep -o '{env}' <<< "$dest" | wc -l)" -eq 1 ] || { echo "$dest"; return 1; }
    done
}

@test "the units run their environment's copy of dp-run, which the host files install" {
    for job in hourly daily probe; do
        grep -qx "ExecStart=/usr/local/libexec/dp/%i/dp-run $job" "$root/deploy/systemd/dp-$job@.service"
    done
}

@test "the build is the default build hook: the target dp of docker-bake.hcl, for arm64 only" {
    grep -q '^target "dp" {' "$root/docker-bake.hcl"
    grep -q 'platforms *= *\["linux/arm64"\]' "$root/docker-bake.hcl"
}

@test "the Dockerfile copies the payload to /turpin/ and the build context lets it in" {
    grep -qx 'COPY .turpin-payload /turpin' "$root/Dockerfile"
    grep -qx '!.turpin-payload' "$root/.dockerignore"
}

# These two, like the verdict test above, need the programme submodule, which
# CI's checkout fetches; they skip in a clone without it.
@test "Turpin reads the profile: its own parser accepts every key and the environments are as listed" {
    [ -f "$root/programme/scripts/deliver/turpinlib/profile.py" ] || skip "no programme submodule"
    # Turpin names the checkout it read on standard error; only the print is compared.
    run --separate-stderr python3 -I -c '
import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1] + "/programme/scripts/deliver")
from turpinlib import profile
p = profile.read_working_tree(Path(sys.argv[1]))
print(p.workload.value, *sorted(p.environments), len(p.host_files))' "$root"
    [ "$status" -eq 0 ]
    [ "$output" = "jobs e4 e5 e6 production 17" ]
}

@test "the programme's profile check passes: what ships, the version bump and the script folders" {
    [ -f "$root/programme/scripts/board/board-shipping.py" ] || skip "no programme submodule"
    python3 "$root/programme/scripts/board/board-shipping.py" -C "$root" check
}
