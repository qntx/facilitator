# Process-test contract fixtures

`TestUSDC.sol`, `TestUSDC.hex`, `TestUSDCPermit.sol`, `TestUSDCPermit.hex`,
`Permit2.hex`, `ExactProxy.hex`, `UptoProxy.hex`, `UptoERC3009Proxy.hex` and
`Multicall3-runtime.hex` are copied verbatim from the r402 repository at commit
`9a9b6897e52926b7d195d5bb5d8273525bbf964a`, paths
`crates/r402-evm/tests/contracts/src/` and
`crates/r402-evm/tests/contracts/artefacts/`.

`TestUSDC` and `TestUSDCPermit` were compiled there with forge v1.8.6 and solc
`0.8.24+commit.e11b9ed9.Darwin.appleclang`; optimizer enabled with 200 runs,
`via_ir` false, `bytecode_hash` none and `cbor_metadata` false. The complete
`TestUSDC.hex` artifact has SHA-256
`57f7f87aae4727793d2c6e0feaa2cd3b6eabb2ba4f152e535387812e9c6b0287` and Ethereum
keccak-256 `0x51793d95700215e4aa7a63c54108f6e4f69153beb57733016ce8d2247ec552b6`.
It implements the ERC-20 surface needed by settlement plus both EIP-3009
`transferWithAuthorization` and `receiveWithAuthorization` overloads.

`TestUSDCPermit` is `TestUSDC` plus the EIP-2612 surface — a `nonces` mapping,
`PERMIT_TYPEHASH` and `permit()` with ecrecover, low-`s` and `v` 27/28
enforcement — and nothing else. `TestUSDCPermit.sol` has SHA-256
`e1453fda1676e8ab12be8ec2964dcb5167ff5b73569645a31f20adf233008c3e`;
`TestUSDCPermit.hex` has SHA-256
`954b1a4f21c19e5977e454acb3c94efcaae41d8681cb14a00d4dae271c6b1230` and Ethereum
keccak-256 `0x78b635a400415fdcbb8b3a7850e0d6c0e31e9546fb7e2aad76c1eba76855d04f`.

The canonical contract artifacts and CREATE2 parameters are those asserted by
r402's chain harness:

- `Permit2.hex` keccak-256
  `0xe2be1e05eedf35dacd66c65c862f8150ff9ab4b6b24b9bbe62be71b6b16cf0f8`,
  salt `0x0000000000000000000000000000000000000000d3af2663da51c10215000000`,
  canonical address `0x000000000022D473030F116dDEE9F6B43aC78BA3`.
- `ExactProxy.hex` keccak-256
  `0xe774d1d5a07218946ab54efe010b300481478b86861bb17d69c98a57f68a604c`,
  salt `0x0000000000000000000000000000000000000000000000003000000007263b0e`,
  canonical address `0x402085c248EeA27D92E8b30b2C58ed07f9E20001`.
- `UptoProxy.hex` keccak-256
  `0x74f7a29cbc3c55f87cdef7f7c551643189e8bb62eed9de67753aebc402b83797`,
  salt `0x000000000000000000000000000000000000000000000000b000000001db633d`,
  canonical address `0x4020a4f3b7b90ccA423B9fabCc0CE57C6C240002`.
- `UptoERC3009Proxy.hex` keccak-256
  `0x67e9be896442100f53169be97953ce811ce19bce9a97ac088d4d91580892e9b7`,
  salt `0x00000000000000000000000000000000000000000000000080000000107b139b`,
  canonical address `0x4020ddd34dA855d0f7C1ab62f92C304015840006`.

All canonical CREATE2 contracts are deployed through the CREATE2 deployer
`0x4e59b44847b379578588920cA78FbF26c0B4956C`, which anvil predeploys.
`Multicall3-runtime.hex` has keccak-256
`0xd5c15df687b16f2ff992fc8d767b4216323184a2bbc6ee2f9c398c318e770891` and is
installed at canonical Multicall3 `0xcA11bde05977b3631167028862bE2a173976CA11`
with `anvil_setCode` when a test chain does not already carry it.
