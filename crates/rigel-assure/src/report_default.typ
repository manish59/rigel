// Rigel's built-in evidence report (ADR 0045): what report.html shows, as a PDF.
// Data: evidence.json; sys.inputs carries what Rigel computes from it (verdict, freeze line,
// the SHA-256 of evidence.json). A project template under reports/*.typ can start from this.

#let ev = json("evidence.json")
#let inp = sys.inputs
#let get(d, k, default: none) = if type(d) == dictionary and k in d and d.at(k) != none { d.at(k) } else { default }
#let mono(s) = text(size: 7.5pt, str(s))
#let word(r) = upper(str(r))
#let colour(r) = if r == "pass" { rgb("#0a6b2d") } else if r == "fail" { rgb("#b00020") } else { rgb("#8a5a00") }
#let res(r) = text(fill: colour(r), weight: "bold", word(r))

#set document(title: "Validation evidence: " + ev.protocol, author: ev.tester)
#set page(
  paper: "a4",
  margin: (x: 1.6cm, y: 1.8cm),
  footer: context [
    #set text(size: 8pt)
    #ev.protocol #h(1fr) evidence.json SHA-256 #inp.at("evidence-sha256").slice(0, 16)... #h(1fr)
    page #counter(page).display() of #counter(page).final().first()
  ],
)
#set text(size: 9.5pt, lang: "en")
#set table(stroke: 0.5pt + luma(160), inset: 4pt)
#show heading.where(level: 2): it => block(above: 1.2em, below: 0.6em, it)

= Validation evidence: #ev.protocol

#let banner(body, c) = block(width: 100%, stroke: 2pt + c, inset: 8pt, align(center, text(fill: c, weight: "bold", body)))

#if ev.dry_run [
  #banner([DRY RUN --- NOT EVIDENCE (#get(ev, "dry_run_reason", default: "uncommitted changes"))], rgb("#b00020"))
]
#if inp.at("frozen") == "true" [
  #banner(inp.at("freeze-line"), rgb("#0a6b2d"))
] else [
  #banner(inp.at("freeze-line"), rgb("#8a5a00"))
]

#let rows = (
  ([Protocol], [#ev.protocol]),
  ([Scope], [#inp.at("scope")]),
  ([Commit], if ev.commit == none [none (not a git repository)] else { mono(ev.commit) }),
  ([Working tree], if ev.clean_tree [clean] else [NOT clean (or no git)]),
  ([Environment], [#get(ev, "environment", default: "(none)")]),
  ([Personal overlay], if get(ev, "personal_overlay", default: false) [APPLIED (environments/.local)] else [none]),
  ([Policy file], {
    let p = get(ev, "policy_file")
    if p == none [none] else [#p.path #mono(p.sha256)]
  }),
  ([Tester], [#ev.tester]),
  ..if get(ev, "executed_via") != none { (([Executed via], [#ev.executed_via]),) },
  ([Started (UTC)], [#ev.started]),
  ([Ended (UTC)], [#ev.ended]),
  ([Rigel version], [#ev.tool_version]),
  ..if get(ev, "tool_build") != none { (([Rigel build], mono(ev.tool_build)),) },
  ..if get(ev, "executable_sha256") != none { (([Executable SHA-256], mono(ev.executable_sha256)),) },
  ..if get(ev, "targets", default: ()).len() > 0 {
    (([Targets], get(ev, "targets").map(mono).join(linebreak())),)
  },
  ..if get(ev, "environment_sha256") != none { (([Environment SHA-256], mono(ev.environment_sha256)),) },
  ([Result], [#text(fill: colour(inp.at("verdict")), weight: "bold", inp.at("verdict-text"))]),
)
#table(
  columns: (4cm, 1fr),
  fill: (x, _) => if x == 0 { luma(240) },
  ..rows.map(((k, v)) => (strong(k), v)).flatten(),
)

== Traceability matrix

#table(
  columns: (auto, 1fr, auto, 1fr, auto),
  table.header([*Requirement*], [*Text*], [*Risk*], [*Tests*], [*Status*]),
  ..ev.traceability.map(t => {
    let req = ev.requirements.find(r => r.id == t.requirement)
    let phases = get(t, "phases", default: ())
    (
      mono(t.requirement),
      [#get(req, "text", default: "")],
      [#get(req, "risk", default: "")],
      t.tests.enumerate().map(((i, p)) => {
        let ph = if i < phases.len() { phases.at(i) } else { "" }
        if ph != "" [\[#ph\] #mono(p)] else { mono(p) }
      }).join(linebreak()),
      res(t.status),
    )
  }).flatten(),
)

== Steps

#for (i, s) in ev.steps.enumerate() [
  #block(breakable: true, width: 100%, stroke: 0.5pt + luma(160), inset: 6pt)[
    *#(i + 1). #s.name* #h(1fr) #res(s.result) \
    #mono(s.path) --- #s.kind#if get(s, "phase") != none [, #s.phase]#if s.verifies.len() > 0 [ --- verifies #s.verifies.join(", ")]
    #if get(s, "expected") != none [ \ *Expected:* #s.expected ]
    #if get(s, "instructions") != none [ \ *Instructions:* #s.instructions ]
    \ *Actual:* #s.actual
    #for c in get(s, "captures", default: ()) [ \ Capture: #mono(c) ]
    #let m = get(s, "manual")
    #if m != none [
      \ Recorded by #m.tester (name as typed; not an electronic signature) at #m.at (UTC)
      #if get(m, "comment") != none [ \ Comment: #m.comment ]
      #if get(m, "screenshot") != none [ \ Screenshot: #mono(m.screenshot) ]
    ]
    #let pubd = get(s, "published", default: (:))
    #if pubd.len() > 0 [
      \ *Published values:*
      #for (k, v) in pubd [ \ #mono(k): #mono(json.encode(v, pretty: false)) ]
    ]
  ]
]

#if get(ev, "setup", default: ()).len() > 0 [
  == Setup steps
  Items without a validation table that ran to prepare the steps (logins, fixtures).
  #table(
    columns: (auto, auto, 1fr),
    table.header([*Item*], [*Status*], [*Detail*]),
    ..ev.setup.map(s => (mono(s.path), res(s.status), [#s.detail])).flatten(),
  )
]

== Deviations

#if ev.deviations.len() == 0 [None.] else {
  table(
    columns: (auto, auto, 1fr),
    table.header([*Step*], [*Kind*], [*Detail*]),
    ..ev.deviations.map(d => (mono(d.step), [#d.kind], [#d.detail])).flatten(),
  )
}

== Manifest

SHA-256 of `evidence.json`: #mono(inp.at("evidence-sha256"))

Every file of the evidence folder is listed in `SHA256SUMS`; `rigel protocol verify` checks the
files and also finds extra ones. The hashes detect accidental or naive changes, not deliberate
tampering by someone with write access: record the SHA-256 of `SHA256SUMS` outside the folder.
This PDF was rendered by Rigel #inp.at("rigel-version") from template #inp.at("template").
