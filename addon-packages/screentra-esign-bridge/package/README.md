# E-sign bridge (screentra.esign-bridge)

This package contains no executable code. Installing and enabling it switches on the e-sign bridge that is built
into the Screentra Cast core (`src/esign_bridge`): System → Add-ons → Signed add-on packages → Enable, then the
**Manage** button on the add-on's card opens the bridge panel (pairing, health, entries, forms, tools) in a window
on the same page; there is no separate page or sidebar entry.

* Pair with a Screentra E-sign server (URL, optional private CA, one-time pairing code, fingerprint confirmation).
* Interactive layouts bound to an e-sign form send each kiosk entry as a signed bridge request; answers must carry
  e-sign's signature over our nonce.
* While e-sign is unreachable, anonymous / external entries wait in the delivery queue; code + PIN and kiosk entries
  are refused with "signing unavailable" (PINs are never stored).
* The only provider of the **E-signature form** destination: the built-in E-Signatures add-on (`screentra.esign`)
  was removed in Screentra Cast 0.1.20.

See `docs/esign/bridge.md` in the Screentra Cast repository.
