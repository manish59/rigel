# UI audit 2026-12-03: Kafka and messaging tabs

Trigger: "kafka UI when testing shows that the UI is not good proper". Audited the Kafka,
Redis, MQTT, NATS and RabbitMQ item tabs against the live `rigel-testenv` brokers, fixed the
findings in `apps/rigel-desktop`, and re-verified end to end.

Screenshots: `docs/ui-audit/messaging/before-*.png` (release build of `69e06c1`) and
`after-*.png` (this change). Window 1360x860, light theme, no environment selected.

## Findings

| # | Severity | Finding | Where | Fix |
|---|---|---|---|---|
| K1 | major | Primary stayed "Produce" on Consume; ⌘↩ produced instead of consuming (`before-kafka-consume.png` shows 2 produces from ⌘↩ on Consume). | `kafka/tab.rs`, `proto_tab.rs` | Primary follows the sub-tab: Message = Produce, Consume = Consume/Stop, Topics = Refresh, Groups = Load groups, Connection = Connect. Connects first when needed. The view is told the active sub-tab (`ProtoView::set_sub`). |
| K2 | major | Consume form ragged: FROM segmented control, PARTITIONS/GROUP/STOP AFTER on different baselines; "STOP AFTER S" wrapped; filter labels unclear; dead space. | `kafka/mod.rs` `consume_panel` | Two rows on one grid (fixed first column + 4 equal columns), captions on one line (`form::cell`), segmented control at input height (`seg_sized`), "Stop after" with a "seconds" suffix, labels "Key equals / Header / JSONPath / Equals / Value contains", section headings with one-line explanations, a status hint line under the form. |
| K3 | minor | "Decode with Schema Registry" checked with no registry. | `kafka/mod.rs` | Disabled with "(no registry set in Connection)" when neither a registry URL nor a profile is set; consume never asks to decode without one. |
| K4 | major | "Produced 2" and "Errors 2" after one produce (info lines counted; the total line count sat next to the Errors chip). | `model.rs` `LineLog::count`, `logpane.rs`, `kafka/tab.rs` | Per-direction counters in `LineLog`; stats count only messages; an Errors stat appears only when there are errors; chip reads "Errors N" only for real errors; the count reads "N messages". |
| K5 | minor | Duplicate filters: Produced/Consumed tabs and All/Sent/Received chips; consumed messages not shown on start. | `logpane.rs`, `proto_tab.rs` | One-direction panes show All / Messages / Errors chips; starting a consume (or subscribe) switches the response pane to Consumed (Received); producing switches to Produced (Sent). |
| M1 | major | Wait / Subscribe: primary still Publish, Start was a small secondary button. | `messaging/tab.rs` | Primary is Subscribe/Stop on Wait / Subscribe, Run on the Redis console, Publish otherwise. Inline Start/Publish/Produce buttons are hidden in tabs (window mode keeps them). |
| M2 | major | "Listen on" empty although the item has a target. | `messaging/bound.rs`, `messaging/mod.rs` | Prefilled with the item's target on load; an empty field falls back to the target when subscribing. |
| M3 | major | "Not connected" right after a successful publish; "Sent 2 / Errors 2" for one publish. | `messaging/tab.rs` | Pill shows Publishing… / Published / Publish failed for one-shot publishes, Listening while subscribed, Ready when idle; counters as K4. |
| M4 | minor | MQTT Message: QoS clipped at the top, empty space above PAYLOAD (rows shrank inside the scrolling page). | `messaging/mod.rs` `publish_tab` | Rows are `flex_none`, the tab no longer forces full height; Format and QoS are grid cells. |
| M5 | minor | Tab title "MQTT tem" truncated with room to spare. | `tabbar.rs` | Width estimate counts capitals and wide glyphs as 9 px (was 7 px for all). |
| G1 | major | Unresolved `{{mq_pw}}` sent literally as the AMQP password (ACCESS_REFUSED). | `model.rs` `leftover_vars`, `messaging/mod.rs`, `kafka/mod.rs`, `proto_tab.rs` | Before connecting/sending, resolved connection fields, target, listen-on and headers are checked; any `{{name}}` left shows "Variable mq_pw is not set. Select an environment or define it." under the request bar and nothing is sent. Kafka checks brokers, SASL, CA, registry and topic (topic is now interpolated too). |
| G2 | minor | `databases/` shown as an empty request folder "databases 0". | `app.rs` `rebuild_rows`, `model.rs` `is_config_dir` | Top-level config dirs (`databases`, `kafka`, `messaging`, `fixtures`, `runs`, `load`, `storage`, `observability`, `files`, `mocks`) are hidden when they hold no requests. |
| G3 | polish | DB footer "1 rows". | `database/mod.rs`, `database/tab.rs` | `count_noun`: "1 row", "2 rows", "1 row affected". |

HTTP and G1: HTTP keeps its current behaviour (inline "Unresolved variable" warning under the
URL, request still sent), because folder variables and pre-request scripts can define values
at send time on that path; protocol items have no such step, so they block. Revisit if HTTP
should block too.

## Verified live (rigel-testenv)

Each: open the item on Consume / Wait / Subscribe, ⌘↩ (primary) to start listening, publish
from the CLI (`~/.local/bin/rigel ...`), screenshot; then ⌘↩ on Message to send from the app.

| Broker | Listen (⌘↩ on Consume / Subscribe) | CLI message received in app | Send from Message tab | Screenshots |
|---|---|---|---|---|
| Kafka `orders` | Consume → Stop, pill Consuming, pane switches to Consumed | yes: `{"order":3001,"status":"live"}` key `live-1`, Consumed 1 | Produced 1, delivered p2 offset 9, no Errors | `after-live-kafka-consume.png`, `after-live-kafka-produce.png` |
| Redis `events` | Subscribe → Stop, Listening | yes: `{"user":"ada","event":"live"}` | Published, Sent 1 | `after-live-redis-subscribe.png`, `after-live-redis-publish.png` |
| MQTT `devices/d1/temp` | Subscribe → Stop, Listening | yes: `23.4` | Published, Sent 1 | `after-live-mqtt-subscribe.png`, `after-live-mqtt-publish.png` |
| NATS `orders.created` | Subscribe → Stop, Listening | yes: `{"id":77}` | Published, Sent 1 | `after-live-nats-subscribe.png`, `after-live-nats-publish.png` |
| RabbitMQ queue `jobs` | Subscribe → Stop, Listening | yes: `{"job":"live"}` (plus 7 messages already queued) | Published, Sent 1 | `after-live-amqp-subscribe.png`, `after-live-amqp-publish.png` |
| RabbitMQ with `{{mq_pw}}`, no env | — | — | blocked: "Variable mq_pw is not set…", Sent 0 | `after-amqp-var.png` |

## Left / follow-ups

- The Format segmented control of message items defaults to Text even when the payload is
  JSON (the editor shows JSON); the format is not saved in the item. Pre-existing, not fixed.
- Kafka Stop ends listening in the UI at once; the broker session itself ends at its next
  record or when "Stop after" passes (engine limitation, `rigel-stream`).
- The config-dir list is a desktop-side filter; the proper home is the workspace walker
  (`rigel-workspace/src/walk.rs`), which already skips `environments/`.
- An empty user folder named like a config dir (e.g. `load/`) is hidden until it holds a request.
