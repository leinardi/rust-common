#!/usr/bin/env bash
#
# This file is part of Runhold.
#
# Copyright (c) 2026 Roberto Leinardi
#
# Runhold is free software: you can redistribute it and/or modify
# it under the terms of the GNU General Public License as published by
# the Free Software Foundation, either version 3 of the License, or
# (at your option) any later version.
#
# Runhold is distributed in the hope that it will be useful,
# but WITHOUT ANY WARRANTY; without even the implied warranty of
# MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
# GNU General Public License for more details.
#
# You should have received a copy of the GNU General Public License
# along with Runhold.  If not, see <http://www.gnu.org/licenses/>.
#
# Adapted from bitgauge/.github/workflows/release.yaml at feaeac0f5634, originally GPL-3.0-or-later, Copyright (c) 2026 Roberto Leinardi.
#
# release-images.sh: the release's image packaging, one subcommand per step, so release.yaml and
# the local rehearsal (make release-rehearsal, scripts/release-rehearsal.sh) run the same code
# (docs/internal/history/rust-port.md, M6 decision 8). Each step records itself in a ledger under
# RELEASE_STATE_DIR and refuses to run before the steps it depends on (exit 3), so the order of
# docs/internal/release.md cannot be broken by a reordered workflow:
#
#   mode         decide fresh, publish, reuse or stop, from the Git tag and each image's
#                :<version> in the destination only (nothing else survives a runner)
#   match        each platform image of every reused image holds the dist/ asset of its binary,
#                byte for byte: an asset that differs is never published beside it
#   build        build each new image once, for every platform, from the dist/ assets (the
#                Dockerfile's prebuilt target), pushed by digest to the source registry with the
#                SBOM and mode=max provenance
#   scan         smoke-test (scripts/image-test.sh --tier smoke) and scan (Trivy) every platform
#                digest of each built index
#   git-tag      gate the version, check every :<version> is absent, then push the Git tag: the
#                point of no return, after every scan
#   copy         skopeo copy --all --preserve-digests of each scanned index to the destination,
#                untagged
#   verify       the destination serves the scanned index under its digest, with its platform
#                images and one SBOM and one provenance attestation per platform
#   attest-sign  require the image's GitHub attestation (or record it unverified), sign the
#                digest with cosign and verify the signature
#   tag          tag the signed digest :<version>, never over an existing tag
#   final        print image, state and digest of every image (after tag)
#   report       print the ledger, each step passed or unverified
#
# A reused image (mode) is never built, copied, signed or tagged again: its signature, and its
# attestation where attestations are checked, are verified by digest before it is reused.
#
# Usage: scripts/release-images.sh <step> [image...]
#
# The images default to every image the step applies to: controller, agent and agent-compose,
# built from deployments/docker/<image>.Dockerfile and published as
# <RELEASE_DEST_PREFIX><image>. The environment (release.yaml sets the release's, the rehearsal
# its own):
#
#   RELEASE_STATE_DIR          the ledger and the plan (required; one per run)
#   RELEASE_VERSION            the Git tag and image tag, vMAJOR.MINOR.PATCH (required)
#   RELEASE_COMMIT             the stamped commit, its first seven characters (required)
#   RELEASE_DATE               the stamped date, the commit date in UTC (required)
#   RELEASE_SOURCE_DATE_EPOCH  BuildKit's SOURCE_DATE_EPOCH (default: the commit time)
#   RELEASE_HEAD_SHA           the commit being released (default: git rev-parse HEAD)
#   RELEASE_PLATFORMS          default linux/amd64,linux/arm64
#   RELEASE_DIST               the release assets <bin>-<os>-<arch> (default: dist)
#   RELEASE_SOURCE_PREFIX      the job-local registry, plain HTTP (default localhost:5000/runhold-)
#   RELEASE_DEST_PREFIX        default ghcr.io/leinardi/runhold-
#   RELEASE_DEST_TLS           true (default) or false, for a plain-HTTP rehearsal registry
#   RELEASE_GIT_REMOTE         origin (default), or marker:<dir>, a directory whose tags/<tag>
#                              file stands in for the Git tag in a rehearsal
#   RELEASE_SIGNING            keyless (default, GitHub OIDC) or key (RELEASE_COSIGN_KEY and
#                              RELEASE_COSIGN_PUB, no transparency log: a rehearsal only)
#   RELEASE_ATTESTATIONS       github (default: gh attestation verify) or unverified
#   RELEASE_SCAN               required (default) or optional: without Trivy on PATH, optional
#                              records the scan unverified instead of failing
#   BUILDX_BUILDER             the Buildx builder (host network, so it reaches the registry)
#   GH_TOKEN                   the token the Git remote and gh read with, on GitHub
#
# Exit status: 0 done, 1 failed, 2 usage, 3 refused (a step out of order), 4 stopped for a human
# (a stop row of docs/internal/release.md's mode table): in 3 and 4 nothing was pushed.

set -euo pipefail
export LC_ALL=C

readonly REFUSED=3
readonly STOPPED=4
readonly ALL_IMAGES="controller agent agent-compose"
readonly RELEASE_TAG_REGEX='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
# Copies and inspects every index, with its digest. skopeo v1.24.1 is released on GitHub but has
# no image on quay.io, so this is v1.22.3, the pin release.yaml held before this script.
readonly SKOPEO_IMAGE=quay.io/skopeo/stable:v1.22.3-immutable@sha256:c0ee1f4edca5c01cb8d5611124f92f3cc47196ecab68aee5d0f90834e00574d5
# The workflow every published artifact must come from, as release.yaml's guard makes it.
readonly SIGNER_WORKFLOW=leinardi/runhold/.github/workflows/release.yaml
readonly SIGNER_IDENTITY=https://github.com/leinardi/runhold/.github/workflows/release.yaml@refs/heads/main
readonly SIGNER_ISSUER=https://token.actions.githubusercontent.com
readonly SPDX_PREDICATE=https://spdx.dev/Document
readonly SLSA_PREDICATE_PREFIX=https://slsa.dev/provenance/

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

usage() {
  sed -n '/^# Usage:/,/^# The images/p' "${BASH_SOURCE[0]}" | sed '$d' | sed 's/^# \{0,1\}//' >&2
  exit 2
}

die() {
  echo "release-images: FAIL: $*" >&2
  exit 1
}

refuse() {
  echo "release-images: REFUSED: $*. Nothing was pushed." >&2
  exit "${REFUSED}"
}

stop_for_human() {
  echo "release-images: STOP: $*. Nothing was pushed and no tag was touched (docs/internal/release.md)." >&2
  exit "${STOPPED}"
}

note() {
  echo "release-images: $*"
}

# One step output for the workflow, when there is one.
output() {
  if [[ -n ${GITHUB_OUTPUT:-} ]]; then
    printf '%s=%s\n' "$1" "$2" >>"${GITHUB_OUTPUT}"
  fi
}

[[ $# -ge 1 ]] || usage
step="$1"
shift
case "${step}" in
  mode | match | build | scan | git-tag | copy | verify | attest-sign | tag | final | report) ;;
  *) usage ;;
esac
for image in "$@"; do
  case " ${ALL_IMAGES} " in
    *" ${image} "*) ;;
    *)
      echo "release-images: unknown image '${image}' (${ALL_IMAGES})" >&2
      exit 2
      ;;
  esac
done

state="${RELEASE_STATE_DIR:?RELEASE_STATE_DIR names the ledger directory of this run}"
mkdir -p "${state}"
readonly LEDGER="${state}/ledger.tsv"
readonly PLAN="${state}/plan.tsv"
readonly MODE_FILE="${state}/mode"
readonly BUILT="${state}/built.tsv"
readonly PLATFORM_DIGESTS="${state}/platforms.tsv"
readonly FINAL="${state}/final.tsv"
touch "${LEDGER}"

# --- The ledger ---------------------------------------------------------------------------------

# ledger_add STEP IMAGE DIGEST RESULT
ledger_add() {
  printf '%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" >>"${LEDGER}"
  note "$1 ${2:--} ${3:--}: $4"
}

# ledger_has STEP IMAGE [DIGEST]: whether STEP is recorded for IMAGE (and DIGEST).
ledger_has() {
  awk -F'\t' -v s="$1" -v i="$2" -v d="${3:-}" \
    '$1 == s && $2 == i && (d == "" || $3 == d) { found = 1 } END { exit !found }' "${LEDGER}"
}

current_mode() {
  [[ -f ${MODE_FILE} ]] || refuse "${step} needs the mode step first"
  cat "${MODE_FILE}"
}

# plan_field IMAGE COLUMN (2: new or reuse, 3: the reused digest)
plan_field() {
  awk -F'\t' -v i="$1" -v c="$2" '$1 == i { print $c }' "${PLAN}"
}

built_digest() {
  [[ -f ${BUILT} ]] || return 0
  awk -F'\t' -v i="$1" '$1 == i { print $2 }' "${BUILT}"
}

# The images a step applies to: those named, else every image the plan holds as new.
new_images() {
  if [[ $# -gt 0 ]]; then
    printf '%s\n' "$@"
  else
    awk -F'\t' '$2 == "new" { print $1 }' "${PLAN}"
  fi
}

require_new() {
  [[ "$(plan_field "$1" 2)" == new ]] ||
    refuse "${step} $1: the plan reuses $1, which is never built, copied, signed or tagged again"
}

# require_done PRIOR IMAGE DIGEST: the per-image order.
require_done() {
  ledger_has "$1" "$2" "$3" || refuse "${step} $2 needs $1 first (digest ${3:-none})"
}

# Every reused image was held to dist/ before anything is published from it or beside it.
require_matched() {
  local image
  for image in ${ALL_IMAGES}; do
    if [[ "$(plan_field "${image}" 2)" == reuse ]]; then
      require_done match "${image}" "$(plan_field "${image}" 3)"
    fi
  done
}

# --- The order of each step, checked before anything else is touched ---------------------------

check_order() {
  local image digest m
  case "${step}" in
    mode)
      [[ ! -f ${MODE_FILE} ]] || refuse "mode was already decided in this run ($(cat "${MODE_FILE}"))"
      ;;
    match)
      current_mode >/dev/null
      [[ $# -eq 0 ]] || refuse "match takes no image: it checks every reused image"
      ;;
    build)
      m="$(current_mode)"
      [[ ${m} == fresh || ${m} == publish ]] || refuse "build in mode ${m}: nothing is built"
      for image in $(new_images "$@"); do
        require_new "${image}"
        [[ -z "$(built_digest "${image}")" ]] || refuse "build ${image}: it was already built in this run"
      done
      ;;
    scan)
      current_mode >/dev/null
      for image in $(new_images "$@"); do
        require_new "${image}"
        [[ -n "$(built_digest "${image}")" ]] || refuse "scan ${image} needs build first"
      done
      ;;
    git-tag)
      m="$(current_mode)"
      [[ ${m} == fresh || ${m} == publish ]] || refuse "git-tag in mode ${m}"
      [[ $# -eq 0 ]] || refuse "git-tag takes no image: it gates every image of the release"
      require_matched
      for image in $(new_images); do
        digest="$(built_digest "${image}")"
        [[ -n ${digest} ]] || refuse "git-tag needs ${image} built and scanned first"
        require_done scan "${image}" "${digest}"
      done
      ;;
    copy)
      current_mode >/dev/null
      for image in $(new_images "$@"); do
        require_new "${image}"
        digest="$(built_digest "${image}")"
        [[ -n ${digest} ]] || refuse "copy ${image} needs build first"
        require_done scan "${image}" "${digest}"
        ledger_has git-tag - ||
          refuse "copy ${image} needs git-tag first: no image reaches the destination before the Git tag"
      done
      ;;
    verify | attest-sign | tag)
      current_mode >/dev/null
      local prior
      case "${step}" in
        verify) prior=copy ;;
        attest-sign) prior=verify ;;
        tag) prior=sign ;;
      esac
      for image in $(new_images "$@"); do
        require_new "${image}"
        digest="$(built_digest "${image}")"
        [[ -n ${digest} ]] || refuse "${step} ${image} needs build first"
        require_done "${prior}" "${image}" "${digest}"
      done
      ;;
    final)
      current_mode >/dev/null
      require_matched
      for image in ${ALL_IMAGES}; do
        if [[ "$(plan_field "${image}" 2)" == new ]]; then
          require_done tag "${image}" "$(built_digest "${image}")"
        fi
      done
      ;;
    report) ;;
  esac
}

# --- Settings, read after the order is known to hold --------------------------------------------

settings() {
  version="${RELEASE_VERSION:?RELEASE_VERSION is the version to release, vX.Y.Z}"
  [[ ${version} =~ ${RELEASE_TAG_REGEX} ]] || die "RELEASE_VERSION '${version}' is not vMAJOR.MINOR.PATCH"
  commit="${RELEASE_COMMIT:?RELEASE_COMMIT is the stamped commit}"
  date="${RELEASE_DATE:?RELEASE_DATE is the stamped date}"
  head_sha="${RELEASE_HEAD_SHA:-$(git -C "${repo_root}" rev-parse HEAD)}"
  source_date_epoch="${RELEASE_SOURCE_DATE_EPOCH:-$(git -C "${repo_root}" log -1 --format=%ct "${head_sha}")}"
  platforms="${RELEASE_PLATFORMS:-linux/amd64,linux/arm64}"
  dist="${RELEASE_DIST:-${repo_root}/dist}"
  source_prefix="${RELEASE_SOURCE_PREFIX:-localhost:5000/runhold-}"
  dest_prefix="${RELEASE_DEST_PREFIX:-ghcr.io/leinardi/runhold-}"
  dest_tls="${RELEASE_DEST_TLS:-true}"
  git_remote="${RELEASE_GIT_REMOTE:-origin}"
  signing="${RELEASE_SIGNING:-keyless}"
  attestations="${RELEASE_ATTESTATIONS:-github}"
  scan_policy="${RELEASE_SCAN:-required}"
  case "${dest_tls}" in true | false) ;; *) die "RELEASE_DEST_TLS must be true or false" ;; esac
  case "${signing}" in
    keyless) ;;
    key)
      [[ -f ${RELEASE_COSIGN_KEY:-} && -f ${RELEASE_COSIGN_PUB:-} ]] ||
        die "RELEASE_SIGNING=key needs RELEASE_COSIGN_KEY and RELEASE_COSIGN_PUB"
      ;;
    *) die "RELEASE_SIGNING must be keyless or key" ;;
  esac
  case "${attestations}" in
    github | unverified) ;;
    *) die "RELEASE_ATTESTATIONS must be github or unverified" ;;
  esac
  case "${scan_policy}" in required | optional) ;; *) die "RELEASE_SCAN must be required or optional" ;; esac
  case "${git_remote}" in
    marker:?*) marker_dir="${git_remote#marker:}" ;;
    marker:) die "RELEASE_GIT_REMOTE=marker: needs a directory" ;;
    origin) marker_dir="" ;;
    *) die "RELEASE_GIT_REMOTE must be origin or marker:<dir>" ;;
  esac
  read -r -a platform_list <<<"${platforms//,/ }"
  if [[ ${dest_tls} == false ]]; then
    tls=--tls-verify=false
  else
    tls=--tls-verify=true
  fi
}

image_binary() {
  case "$1" in
    controller) echo controller ;;
    agent | agent-compose) echo agent ;;
    *) die "no binary for the image $1" ;;
  esac
}

# --- The Git remote -----------------------------------------------------------------------------

# git with the token for this one command, never in the clone's config.
remote_git() {
  if [[ -n ${GH_TOKEN:-} ]]; then
    local auth
    auth="$(printf 'x-access-token:%s' "${GH_TOKEN}" | base64 -w0)"
    if [[ -n ${GITHUB_ACTIONS:-} ]]; then
      echo "::add-mask::${auth}"
    fi
    git -C "${repo_root}" -c "http.https://github.com/.extraheader=AUTHORIZATION: basic ${auth}" "$@"
  else
    git -C "${repo_root}" "$@"
  fi
}

# The commit the remote's tag points at (peeled), or nothing when it is absent. A failed lookup
# fails: it never reads as absent.
remote_tag_commit() {
  local tag="$1" out
  if [[ -n ${marker_dir} ]]; then
    if [[ -f "${marker_dir}/tags/${tag}" ]]; then
      cat "${marker_dir}/tags/${tag}"
    fi
    return 0
  fi
  out="$(remote_git ls-remote origin "refs/tags/${tag}" "refs/tags/${tag}^{}")" ||
    die "could not read the remote's tag ${tag}"
  awk -v peeled="refs/tags/${tag}^{}" -v plain="refs/tags/${tag}" '
    $2 == peeled { p = $1 } $2 == plain { t = $1 } END { print (p != "" ? p : t) }' <<<"${out}"
}

# Every release tag on the remote, one per line.
remote_release_tags() {
  local out
  if [[ -n ${marker_dir} ]]; then
    out=""
    if [[ -d "${marker_dir}/tags" ]]; then
      out="$(find "${marker_dir}/tags" -mindepth 1 -maxdepth 1 -type f -printf '%f\n')"
    fi
  else
    out="$(remote_git ls-remote --tags --refs origin)" || die "could not list the remote's tags"
    out="$(awk -F/ '{ print $NF }' <<<"${out}")"
  fi
  # grep exits 1 when no tag matches, which is the no-release-yet answer; 2 is an error.
  grep -E "${RELEASE_TAG_REGEX}" <<<"${out}" || [[ $? -eq 1 ]]
}

push_git_tag() {
  local tag="$1"
  if [[ -n ${marker_dir} ]]; then
    mkdir -p "${marker_dir}/tags"
    printf '%s\n' "${head_sha}" >"${marker_dir}/tags/${tag}"
    return 0
  fi
  git -C "${repo_root}" rev-parse -q --verify "refs/tags/${tag}" >/dev/null ||
    die "the local tag ${tag} does not exist: release.yaml creates it, annotated, before git-tag"
  [[ "$(git -C "${repo_root}" rev-list -n1 "${tag}")" == "${head_sha}" ]] ||
    die "the local tag ${tag} is not on ${head_sha}"
  remote_git push origin "refs/tags/${tag}"
}

# --- Registries ---------------------------------------------------------------------------------

# skopeo from its pinned image, on the host network (the job-local registries are on localhost),
# with the docker credentials when there are any.
skopeo() {
  local auth=()
  if [[ -f "${HOME}/.docker/config.json" ]]; then
    auth=(-v "${HOME}/.docker/config.json:/auth.json:ro" -e REGISTRY_AUTH_FILE=/auth.json)
  fi
  docker run --rm --network host "${auth[@]}" "${SKOPEO_IMAGE}" "$@"
}

# fetch_raw REF FILE TLS-FLAG: the raw manifest REF serves, into FILE. Returns 1 when the registry
# answers that it knows neither the tag nor the repository; any other failure fails the script,
# so an authentication or network error never reads as absent.
fetch_raw() {
  local ref="$1" file="$2" flag="$3" err
  err="$(mktemp)"
  if skopeo inspect --raw "${flag}" "docker://${ref}" >"${file}" 2>"${err}"; then
    rm -f -- "${err}"
    return 0
  fi
  if grep -qiE 'manifest unknown|name unknown' "${err}"; then
    rm -f -- "${err}"
    return 1
  fi
  echo "release-images: could not tell whether ${ref} exists:" >&2
  cat -- "${err}" >&2
  rm -f -- "${err}"
  exit 1
}

sha256_of() {
  echo "sha256:$(sha256sum <"$1" | cut -d' ' -f1)"
}

# The digest of the destination's IMAGE:<version>, or nothing when it is absent.
dest_tag_digest() {
  local raw
  raw="$(mktemp)"
  if fetch_raw "${dest_prefix}$1:${version}" "${raw}" "${tls}"; then
    sha256_of "${raw}"
  fi
  rm -f -- "${raw}"
}

# --- Signatures and attestations ----------------------------------------------------------------

cosign_flags() {
  cosign_registry=()
  if [[ ${dest_tls} == false ]]; then
    cosign_registry=(--allow-insecure-registry --allow-http-registry)
  fi
}

# Whether REF (by digest) carries this release's signature.
signature_valid() {
  local ref="$1"
  cosign_flags
  if [[ ${signing} == keyless ]]; then
    cosign verify "${cosign_registry[@]}" --certificate-identity "${SIGNER_IDENTITY}" \
      --certificate-oidc-issuer "${SIGNER_ISSUER}" "${ref}" >/dev/null 2>&1
  else
    cosign verify "${cosign_registry[@]}" --key "${RELEASE_COSIGN_PUB}" --insecure-ignore-tlog=true \
      "${ref}" >/dev/null 2>&1
  fi
}

sign_digest() {
  local ref="$1"
  cosign_flags
  if [[ ${signing} == keyless ]]; then
    cosign sign --yes "${cosign_registry[@]}" "${ref}"
  else
    # No transparency log: a throwaway key's signature must never reach the public Rekor. cosign v3
    # refuses --tlog-upload=false next to the TUF-provided signing config it loads by default, so
    # that is switched off too; the config then comes from the key alone, with no Rekor and no TSA.
    COSIGN_PASSWORD="${COSIGN_PASSWORD:-}" cosign sign --yes "${cosign_registry[@]}" \
      --key "${RELEASE_COSIGN_KEY}" --use-signing-config=false --tlog-upload=false "${ref}"
  fi
}

# Whether REF (by digest) carries this workflow's provenance for this commit: prints passed,
# failed, or unverified where attestations are not checked.
attestation_check() {
  local ref="$1"
  if [[ ${attestations} == unverified ]]; then
    echo unverified
  elif gh attestation verify "oci://${ref}" --repo leinardi/runhold \
    --signer-workflow "${SIGNER_WORKFLOW}" --source-ref refs/heads/main \
    --source-digest "${head_sha}" >/dev/null 2>&1; then
    echo passed
  else
    echo failed
  fi
}

# --- Steps --------------------------------------------------------------------------------------

#   Git tag         every image :<version>                     mode
#   absent          all absent                                 fresh
#   absent          any present                                stop before tagging
#   another commit                                             stop
#   on this commit  any present without this release's         stop: needs a human
#                   signature (or, where checked, attestation)
#   on this commit  all present and valid                      reuse
#   on this commit  the rest                                   publish
step_mode() {
  local tag_commit tag_exists=false image digest present=0 reused=0 count=0 check m
  tag_commit="$(remote_tag_commit "${version}")"
  if [[ -n ${tag_commit} ]]; then
    [[ ${tag_commit} == "${head_sha}" ]] ||
      stop_for_human "the tag ${version} points at ${tag_commit}, not at ${head_sha}; tags are immutable, release a new version"
    tag_exists=true
  fi
  : >"${PLAN}.partial"
  for image in ${ALL_IMAGES}; do
    count=$((count + 1))
    digest="$(dest_tag_digest "${image}")"
    if [[ -z ${digest} ]]; then
      printf '%s\tnew\t\n' "${image}" >>"${PLAN}.partial"
      continue
    fi
    present=$((present + 1))
    if [[ ${tag_exists} != true ]]; then
      stop_for_human "${dest_prefix}${image}:${version} exists (${digest}) but the Git tag ${version} does not: the version is held by an image, release a higher version"
    fi
    if ! signature_valid "${dest_prefix}${image}@${digest}"; then
      stop_for_human "${dest_prefix}${image}:${version} (${digest}) carries no valid signature of this release: a tag this workflow did not produce holds the version"
    fi
    check="$(attestation_check "${dest_prefix}${image}@${digest}")"
    if [[ ${check} == failed ]]; then
      stop_for_human "${dest_prefix}${image}:${version} (${digest}) carries no provenance from ${SIGNER_WORKFLOW} for ${head_sha}"
    fi
    ledger_add reuse-verified "${image}" "${digest}" "passed (signature), ${check} (attestation)"
    printf '%s\treuse\t%s\n' "${image}" "${digest}" >>"${PLAN}.partial"
    reused=$((reused + 1))
  done
  if [[ ${tag_exists} != true ]]; then
    m=fresh
  elif [[ ${reused} -eq ${count} ]]; then
    m=reuse
  else
    m=publish
  fi
  mv -- "${PLAN}.partial" "${PLAN}"
  echo "${m}" >"${MODE_FILE}"
  ledger_add mode - - "${m}"
  note "Git tag on this commit: ${tag_exists}. Images present: ${present} of ${count}. Mode: ${m}."
  output mode "${m}"
  output tag-exists "${tag_exists}"
  if [[ ${m} == reuse ]]; then
    output build false
  else
    output build true
  fi
  output new-images "$(awk -F'\t' '$2 == "new" { printf "%s%s", sep, $1; sep = " " }' "${PLAN}")"
}

# The platform digests of INDEX_FILE, one "platform digest" line each, refusing an index that has
# not exactly one image per platform.
index_platforms() {
  local index_file="$1" what="$2" platform digest
  for platform in "${platform_list[@]}"; do
    digest="$(jq -r --arg os "${platform%%/*}" --arg arch "${platform#*/}" '
      [.manifests[] | select(.platform.os == $os and .platform.architecture == $arch) | .digest]
      | if length == 1 then .[0] else empty end' "${index_file}")"
    [[ -n ${digest} ]] || die "${what} has no single ${platform} image"
    echo "${platform} ${digest}"
  done
}

# The images are not rebuilt in a recovery but the assets can be, so only this proves that an asset
# about to be attested and published is the binary the published image runs.
step_match() {
  local image digest binary raw pairs platform pdigest ref container copy asset reused=0
  for image in ${ALL_IMAGES}; do
    [[ "$(plan_field "${image}" 2)" == reuse ]] || continue
    reused=$((reused + 1))
    digest="$(plan_field "${image}" 3)"
    binary="$(image_binary "${image}")"
    raw="$(mktemp)"
    fetch_raw "${dest_prefix}${image}@${digest}" "${raw}" "${tls}" ||
      die "the destination does not serve ${dest_prefix}${image}@${digest}"
    [[ "$(sha256_of "${raw}")" == "${digest}" ]] || die "the destination serves another index for ${image}@${digest}"
    pairs="$(index_platforms "${raw}" "the reused ${image} index")"
    rm -f -- "${raw}"
    while read -r platform pdigest; do
      ref="${dest_prefix}${image}@${pdigest}"
      asset="${dist}/${binary}-${platform//\//-}"
      [[ -f ${asset} ]] || die "the release asset ${asset} does not exist"
      copy="$(mktemp)"
      # Created and never started: only its file is read.
      docker pull --quiet --platform "${platform}" "${ref}" >/dev/null
      container="$(docker create --platform "${platform}" "${ref}")"
      docker cp "${container}:/usr/local/bin/${binary}" "${copy}" >/dev/null
      docker rm -v "${container}" >/dev/null
      docker image rm "${ref}" >/dev/null
      [[ "$(sha256_of "${copy}")" == "$(sha256_of "${asset}")" ]] ||
        stop_for_human "the published ${image} ${platform} image (${pdigest}) runs another ${binary} ($(sha256_of "${copy}")) than ${asset} ($(sha256_of "${asset}"))"
      rm -f -- "${copy}"
    done <<<"${pairs}"
    ledger_add match "${image}" "${digest}" "passed (${#platform_list[@]} platform images run the dist/ ${binary})"
  done
  note "reused images held to dist/: ${reused}"
}

platform_digests_of() {
  awk -F'\t' -v i="$1" '$1 == i { print $2, $3 }' "${PLATFORM_DIGESTS}"
}

step_build() {
  local image binary platform pdigest metadata digest raw builder=()
  if [[ -n ${BUILDX_BUILDER:-} ]]; then
    builder=(--builder "${BUILDX_BUILDER}")
  fi
  for image in $(new_images "$@"); do
    binary="$(image_binary "${image}")"
    for platform in "${platform_list[@]}"; do
      [[ -f "${dist}/${binary}-${platform//\//-}" ]] ||
        die "the release asset ${dist}/${binary}-${platform//\//-} does not exist (make rust-release-binaries)"
    done
    metadata="${state}/build-${image}.json"
    # push=true inside --output rather than --push, which adds a second, tagged exporter. gzip,
    # forced: for a zstd layer skopeo rewrites the index entries, which --preserve-digests then
    # refuses. rewrite-timestamp: SOURCE_DATE_EPOCH sets only the config's and history's times, and
    # the exporter must clamp the layers' file times to it too, or the COPY of the release asset
    # carries the time dist/ was built and two builds of one commit differ (finding 259). It only
    # lowers a time past the epoch, which every asset built after checking the commit out is.
    docker buildx build "${builder[@]}" --platform "${platforms}" --target prebuilt \
      --build-context dist="${dist}" -f "${repo_root}/deployments/docker/${image}.Dockerfile" \
      --output "type=image,name=${source_prefix}${image},push-by-digest=true,name-canonical=true,push=true,compression=gzip,force-compression=true,rewrite-timestamp=true" \
      --provenance mode=max --sbom true \
      --build-arg VERSION="${version}" --build-arg COMMIT="${commit}" --build-arg DATE="${date}" \
      --build-arg SOURCE_DATE_EPOCH="${source_date_epoch}" \
      --metadata-file "${metadata}" "${repo_root}"
    digest="$(jq -r '."containerimage.digest" // empty' "${metadata}")"
    [[ ${digest} =~ ^sha256:[0-9a-f]{64}$ ]] || die "the build of ${image} reported no digest"
    raw="$(mktemp)"
    fetch_raw "${source_prefix}${image}@${digest}" "${raw}" --tls-verify=false ||
      die "the source registry does not serve the ${image} index it was pushed"
    [[ "$(sha256_of "${raw}")" == "${digest}" ]] || die "the source registry serves another ${image} index"
    while read -r platform pdigest; do
      printf '%s\t%s\t%s\n' "${image}" "${platform}" "${pdigest}" >>"${PLATFORM_DIGESTS}"
    done < <(index_platforms "${raw}" "the ${image} index ${digest}")
    rm -f -- "${raw}"
    printf '%s\t%s\n' "${image}" "${digest}" >>"${BUILT}"
    ledger_add build "${image}" "${digest}" passed
    output "${image}" "${digest}"
  done
}

trivy_scan() {
  local ref="$1" platform="$2" name unset_trivy=()
  # Trivy's own defaults (TRIVY_* settings, ./trivy.yaml) are never applied, as in trivy-gate.
  while read -r name; do
    if [[ -n ${name} ]]; then
      unset_trivy+=(-u "${name}")
    fi
  done < <(compgen -e | grep '^TRIVY_' || [[ $? -eq 1 ]])
  env "${unset_trivy[@]}" trivy image --quiet --image-src remote --insecure --scanners vuln \
    --platform "${platform}" --severity HIGH,CRITICAL --ignore-unfixed \
    --ignorefile "${repo_root}/.trivyignore.yaml" --exit-code 1 "${ref}"
}

step_scan() {
  local image digest binary platform pdigest smoke result have_trivy=true trivy_version
  if ! command -v trivy >/dev/null 2>&1; then
    [[ ${scan_policy} == optional ]] || die "trivy is not on PATH, and the scan gate is required"
    have_trivy=false
  else
    trivy_version="$(trivy --version 2>/dev/null | sed -n 's/^Version: //p' | head -n1)"
    note "scanning with Trivy ${trivy_version:-of unknown version}"
  fi
  for image in $(new_images "$@"); do
    digest="$(built_digest "${image}")"
    binary="$(image_binary "${image}")"
    result=passed
    while read -r platform pdigest; do
      # The repository name selects image-test.sh's row: it ends with the image's kind.
      smoke="runhold-release-smoke/${image}:${platform#*/}"
      docker pull --quiet --platform "${platform}" "${source_prefix}${image}@${pdigest}" >/dev/null
      docker tag "${source_prefix}${image}@${pdigest}" "${smoke}"
      if ! "${repo_root}/scripts/image-test.sh" --tier smoke --image "${smoke}" --platform "${platform}" \
        --binary "${dist}/${binary}-${platform//\//-}" --expect-version "${version} ${commit} ${date}"; then
        docker image rm "${smoke}" "${source_prefix}${image}@${pdigest}" >/dev/null
        die "the smoke test of ${image} ${platform} (${pdigest}) failed"
      fi
      docker image rm "${smoke}" "${source_prefix}${image}@${pdigest}" >/dev/null
      ledger_add smoke "${image}" "${pdigest}" passed
      if [[ ${have_trivy} == true ]]; then
        trivy_scan "${source_prefix}${image}@${pdigest}" "${platform}" ||
          die "the scan of ${image} ${platform} (${pdigest}) has a fixable HIGH or CRITICAL finding"
        ledger_add trivy "${image}" "${pdigest}" passed
      else
        result="unverified (trivy is not installed)"
        ledger_add trivy "${image}" "${pdigest}" "${result}"
      fi
    done < <(platform_digests_of "${image}")
    ledger_add scan "${image}" "${digest}" "${result}"
  done
}

step_git_tag() {
  local highest image
  if [[ "$(current_mode)" == publish ]]; then
    [[ "$(remote_tag_commit "${version}")" == "${head_sha}" ]] ||
      die "the tag ${version} is no longer on ${head_sha}"
    ledger_add git-tag - "${head_sha}" "passed (already on this commit)"
    return 0
  fi
  # The last look at the remote before the point of no return: a tag can arrive from outside the
  # workflow while it builds.
  highest="$( (remote_release_tags && echo "${version}") | sort -V | tail -n1)"
  [[ ${highest} == "${version}" ]] ||
    die "${highest} was published while this run was building, so ${version} would be a lower immutable tag; release a higher version"
  [[ -z "$(remote_tag_commit "${version}")" ]] || die "the tag ${version} appeared while this run was building"
  for image in ${ALL_IMAGES}; do
    [[ -z "$(dest_tag_digest "${image}")" ]] ||
      die "${dest_prefix}${image}:${version} appeared while this run was building; release a higher version"
  done
  push_git_tag "${version}"
  ledger_add git-tag - "${head_sha}" passed
}

step_copy() {
  local image digest
  for image in $(new_images "$@"); do
    digest="$(built_digest "${image}")"
    skopeo copy --all --preserve-digests --src-tls-verify=false "--dest-${tls#--}" \
      "docker://${source_prefix}${image}@${digest}" "docker://${dest_prefix}${image}@${digest}"
    ledger_add copy "${image}" "${digest}" passed
  done
}

step_verify() {
  local image digest raw att want predicates platform pdigest attestation sbom provenance copied
  want="${#platform_list[@]}"
  for image in $(new_images "$@"); do
    digest="$(built_digest "${image}")"
    raw="$(mktemp)"
    fetch_raw "${dest_prefix}${image}@${digest}" "${raw}" "${tls}" ||
      die "the destination does not serve ${dest_prefix}${image}@${digest}"
    [[ "$(sha256_of "${raw}")" == "${digest}" ]] ||
      die "the destination serves another index for ${image}@${digest}, not the scanned one"
    copied="$(index_platforms "${raw}" "the copied ${image} index")"
    while read -r platform pdigest; do
      [[ "$(awk -v p="${platform}" '$1 == p { print $2 }' <<<"${copied}")" == "${pdigest}" ]] ||
        die "the copied ${image} index does not hold the scanned ${platform} image ${pdigest}"
    done < <(platform_digests_of "${image}")
    sbom=0
    provenance=0
    while read -r attestation; do
      [[ -n ${attestation} ]] || continue
      att="$(mktemp)"
      fetch_raw "${dest_prefix}${image}@${attestation}" "${att}" "${tls}" ||
        die "the destination does not serve the ${image} attestation manifest ${attestation}"
      predicates="$(jq -r '.layers[].annotations["in-toto.io/predicate-type"] // empty' "${att}")"
      rm -f -- "${att}"
      if grep -qxF "${SPDX_PREDICATE}" <<<"${predicates}"; then
        sbom=$((sbom + 1))
      fi
      if grep -qF "${SLSA_PREDICATE_PREFIX}" <<<"${predicates}"; then
        provenance=$((provenance + 1))
      fi
    done < <(jq -r '.manifests[] | select(.annotations["vnd.docker.reference.type"] == "attestation-manifest") | .digest' "${raw}")
    rm -f -- "${raw}"
    [[ ${sbom} -eq ${want} && ${provenance} -eq ${want} ]] ||
      die "the copied ${image} index carries ${sbom} SBOM and ${provenance} provenance attestations, want ${want} of each (one per platform)"
    ledger_add verify "${image}" "${digest}" "passed (the scanned digest, ${want} platform images, ${sbom} SBOM, ${provenance} provenance)"
  done
}

step_attest_sign() {
  local image digest ref check
  for image in $(new_images "$@"); do
    digest="$(built_digest "${image}")"
    ref="${dest_prefix}${image}@${digest}"
    # release.yaml's attest-build-provenance step attests the digest just before this step.
    check="$(attestation_check "${ref}")"
    case "${check}" in
      failed) die "${ref} carries no provenance from ${SIGNER_WORKFLOW} for ${head_sha}: attest it before signing" ;;
      unverified) ledger_add attest "${image}" "${digest}" "unverified (GitHub attestations need the Actions OIDC token)" ;;
      *) ledger_add attest "${image}" "${digest}" passed ;;
    esac
    sign_digest "${ref}"
    signature_valid "${ref}" || die "the signature of ${ref} does not verify"
    ledger_add sign "${image}" "${digest}" "passed (${signing})"
  done
}

step_tag() {
  local image digest tagged
  for image in $(new_images "$@"); do
    digest="$(built_digest "${image}")"
    # Checked again right before tagging: a version tag that appeared since is never overwritten.
    tagged="$(dest_tag_digest "${image}")"
    [[ -z ${tagged} ]] ||
      die "${dest_prefix}${image}:${version} appeared (${tagged}) while this run was publishing; it was not overwritten"
    skopeo copy --all --preserve-digests "--src-${tls#--}" "--dest-${tls#--}" \
      "docker://${dest_prefix}${image}@${digest}" "docker://${dest_prefix}${image}:${version}"
    [[ "$(dest_tag_digest "${image}")" == "${digest}" ]] ||
      die "${dest_prefix}${image}:${version} does not serve ${digest} after tagging"
    printf '%s\tnew\t%s\n' "${image}" "${digest}" >>"${FINAL}"
    ledger_add tag "${image}" "${digest}" passed
  done
}

step_final() {
  local image
  for image in ${ALL_IMAGES}; do
    if [[ "$(plan_field "${image}" 2)" == reuse ]]; then
      printf '%s\treuse\t%s\n' "${image}" "$(plan_field "${image}" 3)"
    else
      printf '%s\tnew\t%s\n' "${image}" "$(built_digest "${image}")"
    fi
  done
}

check_order "$@"
case "${step}" in
  report)
    cat "${LEDGER}"
    exit 0
    ;;
  final)
    step_final
    exit 0
    ;;
  *) ;;
esac
settings
case "${step}" in
  mode) step_mode ;;
  match) step_match ;;
  build) step_build "$@" ;;
  scan) step_scan "$@" ;;
  git-tag) step_git_tag ;;
  copy) step_copy "$@" ;;
  verify) step_verify "$@" ;;
  attest-sign) step_attest_sign "$@" ;;
  tag) step_tag "$@" ;;
  *) usage ;;
esac
