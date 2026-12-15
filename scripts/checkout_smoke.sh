#!/bin/sh
set -eu

: "${INFRAI_USER_ID:?Set INFRAI_USER_ID to an existing canonical auth user ID}"

curl --silent --show-error --fail-with-body --request POST \
  "http://127.0.0.1:8080/checkout/${INFRAI_USER_ID}/order_9001"
printf '\n'
