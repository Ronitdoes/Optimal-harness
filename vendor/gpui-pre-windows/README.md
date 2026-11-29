# GPUI Windows backend

This is the published Apache-2.0 `gpui-pre-windows` 0.3.14 source from crates.io, based on Zed revision `f126950f9d3b62666f97437ae5d4ccac2272c4db`.

Optimal queues power-saving notifications before invoking GPUI's app callback. Windows can deliver the notification synchronously while GPUI holds an exclusive app borrow during startup. The handler reads the Windows payload immediately and posts a private message without carrying the payload pointer into the queue. Remove the Cargo patch once the GPUI version pinned by GPUI Kit provides this fix.
