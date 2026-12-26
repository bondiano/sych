## Runtime observations

- **CHANGED** `checkout_order_total` (profile `checkout-obs`)
  - diff base: `sha1:1111111111111111111111111111111111111111` (side DIFF_BASE, image `alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc`, input `sha256:682acabbd4c1f66e2509e74a0a6914721c712510164b64742b68297549b38cb4`, env `sha256:088c3c9e056db1c2281e1131096afa5a1e1b16a3e8bc9531fce601d5a8091620`, seed `checkout-v1`)
  - head: `sha1:2222222222222222222222222222222222222222` (side HEAD, image `alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc`, input `sha256:682acabbd4c1f66e2509e74a0a6914721c712510164b64742b68297549b38cb4`, env `sha256:088c3c9e056db1c2281e1131096afa5a1e1b16a3e8bc9531fce601d5a8091620`, seed `checkout-v1`)
  - evidence: base `00000000-0000-0000-0000-000000000001`, head `00000000-0000-0000-0000-000000000002`
  - observation `order-1`
    - scalar `discount_applied`: base `true` -> head `false`
    - scalar `order_total`: base `900` -> head `1000`
    - events `CONTENT_CHANGED` at index 1 (base 2, head 2)
      - base: `cart_priced(items=2) -> order_created(total=900)`
      - head: `cart_priced(items=2) -> order_created(total=1000)`
