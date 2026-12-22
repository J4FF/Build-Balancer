# direct: straight to a machine in the same network

## README

After the section "Files to a machine and back" (before "Lending by itself"):

### In the same network

Your main PC and a worker beside it need not send files to a server on the internet and back.
Allow it on the worker -- in the app under **This machine**, or:

```sh
bb-worker config --direct yes     # the main machine may connect to this one directly
bb-worker config --direct 7750    # ... on this port (else the first free one from 7701 on)
bb-worker config --direct no      # as it was: this machine opens no port
```

From then on a project's files, a job's outputs, `bb files` and the live view go straight
between the two whenever they see each other, and through the relay when they do not -- on the
road, with a firewall in between, or when the connection breaks half way. Nothing else changes.
`bb workers` says `way: direct (192.168.1.20:7701)` or `through the relay`, and the machine's
card in the app shows **direct** or **through the relay**. Both machines need 0.1.16.

It is off until the worker's owner switches it on, because the worker listens on a port then:
only on its private addresses (also those of a VPN such as Tailscale), and it answers nobody but
the main machine it paired with. The system's firewall may ask about it once; allow it for
private networks. On a Linux server with a firewall of its own open the port yourself
(`sudo ufw allow from 192.168.1.0/24 to any port 7701 proto tcp`).

Files a worker got this way lie in its data folder, sealed, in up to half of the disk it lends
(20 GiB at most). Outputs you do not fetch at once are brought to the relay a minute later, so
`bb fetch` works the next day, too, when the worker is off.

In "Security", after "Transport":

- **The direct way** (off by default). A worker that allows it listens on its private addresses.
  In the TLS 1.3 handshake it shows the certificate it named in its sealed status, and the main
  machine a key derived from what the two agreed on when they paired; anyone else gets nothing
  but a failed handshake, and is not listened to after five of them. What travels is sealed as it
  is for the relay. The main machine cannot switch it on.

In "Set it up", where it says "no port to open": stays true, that is the default.

In "Known limits and plans" replace the point "Everything goes through the relay, also between
machines in one network ..." with the points under "Known limits" below.

## ARCHITECTURE

After "The relay's interface":

## The direct way

`Relay` (`crates/bb_core/src/client.rs`) asks something nearer first when it was given one
(`Relay::with_near`, the trait `near::Near`): for blobs, and for the messages of channels. What
that does not take or does not have goes to the relay, so everything above a `Relay` -- the
transfer of trees, the live view, whatever uses a channel next -- is the same for both ways.

**The worker's server** (`worker/src/direct.rs`), when `Config::direct` says so: one listener for
each private address (`near::usable`: RFC 1918, 169.254/16, fc00::/7, and 100.64/10, where
Tailscale and its like live), looked at again every 15 seconds. The certificate is made at every
start. `WorkerStatus` tells `lan`, `direct_port` and `direct_fp` (its SHA-256). A client has to
show the key `HKDF(pair key, "build-balancer/direct/v1")` in the handshake; a wrong one is
counted for its address, and after five the address is shut out for ten minutes. Twelve
connections for each address, 5 seconds for a handshake, 17 MiB for a request. It answers
`/v1/info`, `/v1/blobs/has|put|get`, `POST /v1/ch/<its inbox>` and `GET`/`DELETE` of its
channels, in the relay's words, and nothing else.

**The store** (`worker/src/store.rs`, `<data>/direct`): a file for each pack that came, with a
table at its end. It holds half of the lent disk, 20 GiB at most. What was used in the last day
never makes room for something new; then the new goes to the relay. Unused files go after 14 days
(after one when the way is switched off), all of them with the last project. A worker looks for
blobs there first and at the relay next, whichever way each of them came: half a project here and
half of it there is a whole one.

**The main machine** (`cli/src/direct.rs`) tries all told addresses at once, for 0.6 seconds at
most (3 where one took the connection) and while it reads the project; only the pinned certificate and the worker's own id count.
One that does not answer is not asked again for three minutes, unless the worker says something
new or this machine's own addresses changed (`direct.json`).

| What | Which way |
| --- | --- |
| A project's files | direct, when the job is for one worker (`-w`, or there is only one). A job several workers may take has them at the relay. |
| Outputs | They stay in the worker's store when the job says `near` and it listens (`Done::near`), and are fetched there. |
| `bb files` | direct, both ways (`FilesReply::near`) |
| The live view | its orders and frames, while the main machine reads them there |
| Orders for jobs, job events, status | the relay: it keeps them while a side is away |

**What the relay needs after all.** Outputs that lie at a worker are brought to the relay by it
when the main machine did not say that it has them (`ORDER_BLOBS` "taken"), a minute after it was
last heard, an hour after the job in any case, and after a restart (the file `near` in the job's
folder). A main machine that finds the way gone asks for it at once ("push") and fetches them
from the relay as they come.

**A channel** goes directly while its reader comes back within four seconds. Else the worker
sends what was not fetched to the relay, in its order, and everything after it. The reader goes on
there; messages it had already are known by their nonce. An order that came directly and through
the relay is done once, by its nonce, too.

`BB_DIRECT_LOOPBACK=1` (for the tests on one machine) makes 127.0.0.1 a private address and the
only one that is listened at.

## guide

  way in bb workers --json: "direct" -- files go straight to that worker, large projects and
  outputs cost little; "relay" -- they go through the relay, over the internet line.
  direct_hint there says what its owner could switch on (bb-worker config --direct yes): tell
  the user, it cannot be done from here.

## Tested

On one Windows machine, relay, main machine and worker on 127.0.0.1 (`BB_DIRECT_LOOPBACK=1`);
the machine was under full load by other builds, so the times are rough.

- `tools/smoke.d/direct.sh`: off by default; switched on, the files of a job, its outputs and
  `bb files` go past the relay; switched off, everything goes through the relay again, also
  outputs that lay at the worker; a stranger gets no answer.
- What goes wrong: the worker killed, and the direct way switched off, in the middle of an
  upload (668 and 858 MiB: the job ran once, its output was right); outputs of a worker that is
  away; a closed port (`bb workers` takes 0.7 to 2 s); another worker at the same address (not
  taken for the right one); no certificate, another one, no TLS; five wrong logins; 40 silent
  connections (they held the way up for 15 s, the relay did the work meanwhile).
- A 0.1.15 worker with this main machine and the other way round: jobs with outputs and
  `bb files`, through the relay.
- The channels of the live view with made-up messages: 3000 small and 300 large ones in order
  and once, also with a reader that stops for 7 s and with the way switched off in the middle.
- The app: the switch and the cards in `demo.uis`, and its card of a worker connected directly.

Measured, `bb run` from start to end, the relay behind a line of 1 MB/s up, 6 MB/s down, 28 ms:

| | through the relay | directly |
| --- | --- | --- |
| 30 MB in 240 files there | 43 s | 5 s |
| 30 MB in one file there | 38 s | - |
| 20 MB of outputs back | 27 s | 3 s |
| 500 MB in 4000 files there | (over 8 minutes at 1 MB/s) | 63 to 75 s: 14 s for the way, 36 s for the worker to write the files |
| 500 MB in one file there | (over 8 minutes) | 21 to 34 s |
| 200 MB of outputs back | - | 23 to 30 s |

## Known limits

- Never tried between two real machines, in a real network, or on Linux and macOS (it compiles
  there). macOS may ask whether the program may use the local network.
- The live view goes directly by the same channels, but was not tried with a real screen.
- A job that several workers may take has its files at the relay. Orders for jobs, their events
  and the status always go through the relay: without it nothing runs, also in one network.
- The firewall is not changed. Where it lets nothing in, `bb workers` and the app say so.
- IPv6 link-local addresses (fe80::) are not used.
- Somebody in the same network can hold the worker's port up with silent connections. Files go
  through the relay meanwhile.
- What lies in the direct store does not count as disk the jobs use; it has a limit of its own.
- A worker that is switched off for good within a minute after a job, before anybody fetched the
  outputs, takes them with it.
