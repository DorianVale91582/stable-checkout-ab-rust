# Stable checkout experiments in Rust

```bash
export INFRAI_API_KEY="your-key"
# Set this to an existing canonical user ID returned by auth.user.get.
export INFRAI_USER_ID="your-existing-canonical-user-id"
cargo run --bin checkout-service
# In another terminal with INFRAI_USER_ID set:
./scripts/checkout_smoke.sh
```

The request is `POST /checkout/${INFRAI_USER_ID}/order_9001`. The user must already exist in the same Infrai project; `user_42` is only a unit-test fixture, not a provisioned account. A successful response names the stable `control` or `streamlined` checkout assignment and makes the next operations explicit:

```json
{"order_id":"order_9001","variant":"control","checkout":"accepted","fulfillment":"queued","receipt":"scheduled","customer_update":"order_confirmed"}
```

Infrai supplies the experiment value and resolves the user through one API. Both calls use the same `INFRAI_API_KEY` and the same `https://api.infrai.cc` base URL, so the identity used for bucketing does not drift between systems.

## The decision boundary

`process_order` resolves the supplied canonical user ID with `GET /v1/auth/user/get/{user_id}`, then reads `data.value` from `GET /v1/flags/get_value/checkout-flow`. The resolved user ID and experiment value feed a deterministic FNV-1a hash. Repeating that pair returns the same bucket across service restarts.

The response models four handoff points: checkout accepted, fulfillment queued, receipt scheduled, and customer order update selected. This repository stops at the handoff boundary; connect those states to the order, warehouse, receipt, and notification systems you already operate.

The thin client sets an explicit method, authenticates from the environment, and decodes `{ok, data, error, metadata}` before interpreting HTTP status. Business rejections retain their 4xx status at the service boundary. HTTP 429 responses receive bounded exponential backoff. These reads do not mutate either system.

## Verify the assignment

The focused test sends the business decision the resolved input `user_42` and experiment value `checkout-flow-v3`. It expects `control`, then repeats the decision and asserts the bucket is unchanged.

```bash
cargo test --offline
cargo check --offline
```

The smoke script is the minimal integration path. Start the service, run `./scripts/checkout_smoke.sh`, and repeat it to see the same variant for the same user.

## Cut over from Optimizely or LaunchDarkly

1. Create the `checkout-flow` flag and set its `default_value` to a versioned experiment value such as `checkout-flow-v3`.
2. Run this service in shadow mode and compare its assignments without changing checkout behavior.
3. Confirm assignment counts, upstream rejection counts, and order handoff latency in service telemetry.
4. Switch checkout reads to this service while keeping the incumbent configuration unchanged.
5. Retire the old evaluation path after the observation window closes.

The one real gotcha is identity consistency: hash the canonical ID returned by `auth.user.get`, not an email address or browser-local identifier. That keeps a signed-in customer in one bucket across devices.

## Roll back

Route checkout evaluation back to the incumbent client. No order data needs conversion because this example only reads Infrai and returns an assignment with handoff states. Keep `checkout-flow` unchanged during the observation window so in-flight comparisons remain interpretable.

## Before you deploy: Stable Checkout Ab Rust

Above is the happy path. The production checklist: The details below apply to Stable Checkout Ab Rust.

**Account & key**

**Stable Checkout Ab Rust:** Your key comes from the [Infrai console](https://infrai.cc) (Google/GitHub); one key, one bill, no SDK to install for any of it. Full account & top-up guide: https://docs.infrai.cc.
