// reports/summary.typ: a one-page validation summary.
#let ev = json("evidence.json")
#set document(title: "Validation summary: " + ev.protocol)
#set page(paper: "a4", numbering: "1 / 1")
#set text(size: 10pt)

= Validation summary: #ev.protocol

#table(
  columns: (auto, 1fr),
  [Commit], [#ev.commit],
  [Frozen], [#sys.inputs.at("freeze-line")],
  [Tester], [#ev.tester],
  [Run], [#ev.started to #ev.ended (UTC)],
  [Verdict], [*#sys.inputs.at("verdict-text")*],
)

== Requirements
#table(
  columns: (auto, 1fr, auto),
  [*Id*], [*Requirement*], [*Status*],
  ..ev.traceability.map(t => (
    t.requirement,
    ev.requirements.find(r => r.id == t.requirement).text,
    upper(t.status),
  )).flatten(),
)

== Findings
// Values a test published with rigel.evidence.publish(key, value).
#for s in ev.steps.filter(s => s.at("published", default: (:)).len() > 0) [
  *#s.name* (#upper(s.result)):
  #for (k, v) in s.published [ #k = #repr(v); ]
  \
]

SHA-256 of evidence.json: #raw(sys.inputs.at("evidence-sha256"))
