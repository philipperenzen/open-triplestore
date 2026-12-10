<script>
  // @ts-nocheck
  import { tHtml } from '../lib/i18n/html';
  // No-code SHACL builder. Renders the parsed shapes model as editable cards
  // with model-driven pickers (target/path datalists fed by the dataset's real
  // classes + properties) and typed constraint controls. Every edit mutates the
  // structured model and re-serialises to Turtle, so the source view stays in
  // sync. SHACL the model doesn't edit (SPARQL constraints, shared structures,
  // …) is retained verbatim (`extraQuads`) and flagged via `hasUnsupported`,
  // so the cards stay editable for the modelled constructs while everything
  // else round-trips untouched.
  import {
    parseShapesGraph,
    serializeShapesGraph,
    makeCurie,
    renderPath,
    shortLocal,
    SEVERITY_VIOLATION,
    SEVERITY_WARNING,
    SEVERITY_INFO,
    SH,
  } from '../lib/shaclModel.ts';
  import {
    Plus,
    Trash2,
    Target,
    Crosshair,
    Lock,
    AlertTriangle,
    FileCode,
    SlidersHorizontal,
    Box,
    Type,
    Hash,
    Calendar,
    Link2,
    ListChecks,
    Database,
    HelpCircle,
    ChevronDown,
    Search,
    X,
  } from 'lucide-svelte';
  import Select from './Select.svelte';
  import Combobox from './Combobox.svelte';
  import { shortenIRI, expandPrefix, prefixesVersion } from '../lib/rdf-utils.js';
  import { Link } from '../lib/router/index.js';
  import { t as i18nT } from 'svelte-i18n';
  import { tick, onDestroy } from 'svelte';
  import { createShapesParser, isLargeShapesDocument } from '../lib/shapesParse.ts';
  import { formatBytes } from '../lib/format.ts';

  /** Turtle source (two-way: parent binds shapesContent here). */
  export let turtle = '';
  /** @type {{ classes: Array<{iri: string, label?: string, count?: number}>, properties: Array<{iri: string, label?: string, count?: number}> } | null} */
  export let modelContext = null;
  /**
   * Called with regenerated Turtle whenever the model is edited. On a large
   * document that happens after a short pause rather than on every edit (see
   * flush()); `onEdit` reports the edit itself straight away.
   */
  export let onChange = (_ttl) => {};
  /** Called on every edit, before its Turtle exists, so a dirty flag can show at once. */
  export let onEdit = () => {};
  /**
   * Called with `{ count, parseError }` whenever the model is replaced or its
   * shape list changes; `count` is null while a large document is still being
   * parsed. This is the page's only parse of the text, so the toolbar count
   * and the invalid-Turtle flag come from here too.
   */
  export let onParsed = (_info) => {};
  export let loading = false;
  /**
   * Binding targets the containing shape graph is applied to (datasets / named
   * graphs) — surfaced per shape as a "Used by" line so authors can see where a
   * shape actually runs. Empty in standalone / dataset-shapes mode.
   *
   * Either a bare IRI string or an already-resolved `{ iri, label?, datasetId? }`
   * — see parseUsageTarget.
   * @type {Array<string | { iri?: string, target?: string, label?: string, name?: string, datasetId?: string }>}
   */
  export let usageTargets = [];

  const XSD = 'http://www.w3.org/2001/XMLSchema#';
  const RDF = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#';
  const DATATYPES = [
    'xsd:string', 'xsd:boolean', 'xsd:integer', 'xsd:decimal', 'xsd:double',
    'xsd:float', 'xsd:date', 'xsd:dateTime', 'xsd:time', 'xsd:gYear',
    'xsd:anyURI', 'rdf:langString',
  ];
  $: NODE_KINDS = [
    { v: SH + 'IRI', label: 'IRI' },
    { v: SH + 'BlankNode', label: $i18nT('components.shapeBuilder.nodeKind.blankNode') },
    { v: SH + 'Literal', label: $i18nT('components.shapeBuilder.nodeKind.literal') },
    { v: SH + 'BlankNodeOrIRI', label: $i18nT('components.shapeBuilder.nodeKind.blankNodeOrIri') },
    { v: SH + 'IRIOrLiteral', label: $i18nT('components.shapeBuilder.nodeKind.iriOrLiteral') },
    { v: SH + 'BlankNodeOrLiteral', label: $i18nT('components.shapeBuilder.nodeKind.blankNodeOrLiteral') },
  ];

  let model = { prefixes: {}, shapes: [], canRoundTrip: true };
  let _lastTurtle = null;
  let _seq = 0;

  // ── Loading the model ──────────────────────────────────────────────────────
  // Re-parse only when the Turtle changed outside this component. Called as a
  // function so that `turtle` alone is the dependency: listing _lastTurtle as
  // well re-ran the parse on the OLD text whenever commit() moved it ahead of
  // a parent that had not passed the new text down yet.
  $: syncFromTurtle(turtle);

  const parser = createShapesParser();
  /** A large document is being parsed off the main thread. */
  let parsing = false;
  let parsingSize = 0;
  let _parseSeq = 0;
  /**
   * Whether the loaded document is large enough that commits are deferred and
   * the shape list is windowed. Fixed per load, so a model does not switch
   * behaviour halfway through an editing session.
   */
  let largeDoc = false;

  function syncFromTurtle(ttl) {
    if (ttl === _lastTurtle) return;
    _lastTurtle = ttl;
    // Text from outside replaces whatever edit was still waiting to be written.
    cancelCommit();
    const seq = ++_parseSeq;
    if (!isLargeShapesDocument(ttl)) {
      parser.cancel();
      parsing = false;
      largeDoc = false;
      setModel(parseShapesGraph(ttl));
      return;
    }
    largeDoc = true;
    parsing = true;
    parsingSize = ttl.length;
    onParsed({ count: null, parseError: null });
    parser.parse(ttl).then(
      (g) => {
        if (!g || seq !== _parseSeq) return;
        parsing = false;
        setModel(g);
      },
      (e) => {
        if (seq !== _parseSeq) return;
        parsing = false;
        setModel({ prefixes: {}, shapes: [], canRoundTrip: false, parseError: e?.message || 'Invalid Turtle' });
      },
    );
  }

  function setModel(g) {
    model = withIds(g);
    // A new document starts with a fresh list view.
    pinnedIds = new Set();
    showAllPropsFor = {};
    shapeLimit = SHAPE_PAGE;
    listVersion++;
    report();
  }

  function report() {
    onParsed({ count: model.shapes.length, parseError: model.parseError || null });
  }
  // makeCurie also falls back to the well-known / prefix-service tables, which
  // are plain module state: without naming $prefixesVersion here, every CURIE
  // rendered before the snapshot lands would keep its weaker form for the life
  // of the page. disp() and renderPath() both read `curie`, so rebuilding it is
  // what makes them recompute.
  $: curie = ($prefixesVersion, makeCurie(model.prefixes || {}));
  $: editable = model.canRoundTrip && !model.parseError;
  $: classOptions = modelContext?.classes || [];
  $: propOptions = modelContext?.properties || [];
  $: classSuggestions = classOptions.map((c) => ({ value: disp(c.iri), label: c.label || disp(c.iri), hint: c.count ? `${disp(c.iri)} · ${c.count}` : disp(c.iri) }));
  $: propSuggestions = propOptions.map((p) => ({ value: disp(p.iri), label: p.label || disp(p.iri), hint: p.count ? `${disp(p.iri)} · ${p.count}` : disp(p.iri) }));

  function withIds(g) {
    for (const s of g.shapes) {
      if (s._id == null) s._id = ++_seq;
      for (const p of s.properties) {
        if (p._id == null) p._id = ++_seq;
        if (p._vt == null) p._vt = valueTypeOf(p.c);
      }
    }
    return g;
  }

  // ── Writing the model back ─────────────────────────────────────────────────
  // Serialising a 20 MB model takes a few hundred milliseconds, so on a large
  // document each edit only schedules it; the Turtle is written once the edits
  // pause, and at once whenever the parent calls flush() (save, switching to
  // the source view) or this component goes away.
  const COMMIT_DELAY_MS = 400;
  let commitTimer = null;

  function writeTurtle() {
    const ttl = serializeShapesGraph(model);
    _lastTurtle = ttl; // set before onChange so the parent's echo won't re-parse
    onChange(ttl);
  }
  function commit() {
    _haystacks = null;
    if (!largeDoc) {
      writeTurtle();
      return;
    }
    onEdit();
    clearTimeout(commitTimer);
    commitTimer = setTimeout(() => {
      commitTimer = null;
      writeTurtle();
    }, COMMIT_DELAY_MS);
  }
  function cancelCommit() {
    clearTimeout(commitTimer);
    commitTimer = null;
  }
  /** Write an edit still waiting for the pause to the parent now. */
  export function flush() {
    if (commitTimer == null) return;
    cancelCommit();
    writeTurtle();
  }
  /**
   * Drop an edit still waiting for the pause and rebuild the model from the
   * current text, for a reload that may bring back the very same text.
   */
  export function discardPending() {
    if (commitTimer == null) return;
    cancelCommit();
    _lastTurtle = null;
    syncFromTurtle(turtle);
  }
  onDestroy(() => {
    flush();
    parser.cancel();
  });

  function touch() {
    model = model;
    commit();
  }

  // ── Windowed shape list ────────────────────────────────────────────────────
  // A large graph holds thousands of shapes, each card a dozen inputs and
  // pickers; rendering them all at once never finished. Past one page the list
  // shows a filter and one page at a time. Small graphs render as before.
  const SHAPE_PAGE = 25;
  // Up to this many shapes (in a document below the large-document size) the
  // list renders whole, exactly as it did before windowing existed.
  const WINDOW_MIN_SHAPES = 100;
  // In a windowed list, a shape with more properties than this shows the first
  // PROP_PREVIEW behind a "Show all" button.
  const PROP_CAP = 30;
  const PROP_PREVIEW = 20;
  let shapeLimit = SHAPE_PAGE;
  let filterInput = '';
  let shapeFilter = '';
  let filterTimer = null;
  /** Shapes added here: shown whatever the filter or page, until the next load. */
  let pinnedIds = new Set();
  let showAllPropsFor = {};
  /** Bumped when shapes are loaded, added or removed: what the filter runs over. */
  let listVersion = 0;
  let builderEl;

  function onFilterInput() {
    clearTimeout(filterTimer);
    filterTimer = setTimeout(() => {
      shapeFilter = filterInput;
      shapeLimit = SHAPE_PAGE;
    }, 150);
  }
  function clearFilter() {
    clearTimeout(filterTimer);
    filterInput = '';
    shapeFilter = '';
    shapeLimit = SHAPE_PAGE;
  }

  // Lower-cased search text per shape: its name, IRI and CURIE, targets and
  // property paths. Built on the first filtered search and dropped on every
  // edit, so a renamed shape is found under its new name.
  let _haystacks = null;
  function haystackOf(s, show) {
    if (!_haystacks) _haystacks = new Map();
    let h = _haystacks.get(s);
    if (h == null) {
      const parts = [s.iri, show(s.iri), s.name || ''];
      for (const t of s.targets || []) parts.push(t.value, show(t.value));
      for (const p of s.properties || []) {
        if (p.path) parts.push(p.path, show(p.path));
        if (p.pathExpr) parts.push(renderPath(p.pathExpr, curie));
        if (p.iri) parts.push(p.iri, show(p.iri));
      }
      h = parts.join('\n').toLowerCase();
      _haystacks.set(s, h);
    }
    return h;
  }
  // Arguments, not closure reads, so the block re-runs when they change; the
  // model itself is read inside on purpose, so editing one field does not
  // re-run the filter over every shape (an edited card stays on screen even if
  // it stops matching, which is also what one wants while typing in it).
  function matchShapes(_version, query, show) {
    const q = String(query || '').trim().toLowerCase();
    if (!q) return model.shapes;
    return model.shapes.filter((s) => haystackOf(s, show).includes(q));
  }
  $: windowed = largeDoc || model.shapes.length > WINDOW_MIN_SHAPES;
  $: matched = matchShapes(listVersion, shapeFilter, disp);
  $: filterActive = shapeFilter.trim() !== '';
  // `model` is named so every edit hands the each-block a fresh list: the
  // cards are mutated in place, and this is what makes them re-render.
  $: visibleShapes = (model, windowed ? pageOf(matched, shapeLimit, pinnedIds) : model.shapes);
  function pageOf(list, limit, pinned) {
    const page = list.slice(0, limit);
    if (!pinned.size) return page;
    const onPage = new Set(page.map((s) => s._id));
    for (const s of model.shapes) if (pinned.has(s._id) && !onPage.has(s._id)) page.push(s);
    return page;
  }
  function shownProps(shape, all, capped) {
    const props = shape.properties;
    return capped && props.length > PROP_CAP && !all[shape._id] ? props.slice(0, PROP_PREVIEW) : props;
  }

  // ── IRI display / expansion ────────────────────────────────────────────────
  // disp() feeds editable inputs, so a CURIE it shows must survive expand():
  // one that does not would be stored verbatim as the IRI the moment the field
  // is committed, silently corrupting the shape. The abbreviated branch is
  // checked outright — `expand(c) === iri` — so it is safe by construction.
  //
  // The other branch, where the IRI is shown in full, is NOT proven: expand()
  // sees a bare IRI and cannot tell a scheme from a prefix label, so a value
  // like `geo:Amsterdam` still expands against the `geo` prefix on commit. The
  // PN_LOCAL_SHAPE guard below narrows that to tokens a CURIE could plausibly
  // be, which covers the realistic cases; it is a heuristic, not a proof, and
  // an IRI shown verbatim has no better form to fall back to anyway.
  // Reactive rather than a plain function declaration: the markup calls disp()
  // everywhere, and the compiler cannot see through a function body that `curie`
  // is what it depends on. Rebuilding disp when curie does is what makes the
  // rendered CURIEs recompute once the prefix snapshot lands — and for the same
  // reason the helpers that render CURIEs (targetChipText, constraintChips,
  // dtValue) take disp as an argument: naming it at the call site is what makes
  // the markup depend on it.
  $: disp = makeDisp(curie);
  function makeDisp(toCurie) {
    return (iri) => {
      if (!iri) return '';
      const c = toCurie(iri);
      if (c.startsWith('<')) return iri;
      return expand(c) === iri ? c : iri;
    };
  }
  // A CURIE-shaped token: optional prefix label (the empty label is legal Turtle)
  // + local part. PN_LOCAL_SHAPE is deliberately a LOOSER copy of the
  // serializer's own local-name rule rather than an import of it: this one only
  // has to separate "something a CURIE could plausibly be" from "an IRI whose
  // scheme happens to collide with a prefix label", and being wider than the
  // emitter is the safe direction — it can only ever expand a token the emitter
  // would also have been willing to write. A leading digit is legal Turtle
  // PN_LOCAL, so `foaf:2ndName` is a CURIE the author meant, not a scheme.
  const CURIE_SHAPE = /^([A-Za-z][\w.+-]*)?:([\s\S]*)$/;
  const PN_LOCAL_SHAPE = /^[A-Za-z0-9_][A-Za-z0-9_.-]*$/;
  function expand(token) {
    if (!token) return '';
    const t = token.trim();
    if (/^(https?:|urn:|mailto:)/.test(t)) return t;
    const m = CURIE_SHAPE.exec(t);
    if (!m) return t;
    const label = m[1] ?? '';
    const local = m[2];
    // The document's own prefixes win: an author who declared the prefix meant
    // the CURIE, whatever its local part looks like.
    const declared = model.prefixes?.[label];
    if (typeof declared === 'string') return declared + local;
    // They are not the only ones curie() can produce — well-known ones (sh:,
    // xsd:, foaf:, …) must expand too, or a value shown as a CURIE could not be
    // typed back in. But only for tokens curie() could actually have EMITTED:
    // the well-known/service tables also hold labels that are real IRI schemes,
    // so 'geo:52.37,4.89' (a geo URI disp() shows verbatim) used to come back as
    // http://www.opengis.net/ont/geosparql#52.37,4.89 on the next commit.
    if (!PN_LOCAL_SHAPE.test(local)) return t;
    return expandPrefix(t, model.prefixes) ?? t;
  }

  // ── Value type (literal / class / iri / blank / any) ────────────────────────
  function valueTypeOf(c) {
    if (c.datatype) return 'literal';
    if (c.class) return 'class';
    if (c.nodeKind === SH + 'IRI') return 'iri';
    if (c.nodeKind === SH + 'BlankNode') return 'blank';
    return 'any';
  }
  function applyValueType(p) {
    const c = p.c;
    delete c.datatype;
    delete c.class;
    delete c.nodeKind;
    if (p._vt === 'literal') c.datatype = XSD + 'string';
    else if (p._vt === 'iri') c.nodeKind = SH + 'IRI';
    else if (p._vt === 'blank') c.nodeKind = SH + 'BlankNode';
    // 'class' leaves class empty until the picker fills it; 'any' clears all.
    touch();
  }

  // ── Field setters (delete when emptied) ─────────────────────────────────────
  function setStr(obj, key, value) {
    if (value == null || value === '') delete obj[key];
    else obj[key] = value;
    touch();
  }
  function setNum(obj, key, value) {
    if (value === '' || value == null || Number.isNaN(Number(value))) delete obj[key];
    else obj[key] = Number(value);
    touch();
  }
  function setIri(obj, key, value) {
    const iri = expand(value);
    if (!iri) delete obj[key];
    else obj[key] = iri;
    touch();
  }
  function toggleRequired(p, on) {
    if (on) p.c.minCount = 1;
    else delete p.c.minCount;
    touch();
  }
  function toggleSingle(p, on) {
    if (on) p.c.maxCount = 1;
    else delete p.c.maxCount;
    touch();
  }

  // ── Structural edits ────────────────────────────────────────────────────────
  function baseNs() {
    const std = new Set([
      SH, RDF,
      'http://www.w3.org/2000/01/rdf-schema#',
      XSD,
      'http://www.w3.org/2002/07/owl#',
      'http://www.w3.org/2004/02/skos/core#',
      'http://purl.org/dc/terms/',
    ]);
    for (const [, ns] of Object.entries(model.prefixes)) if (!std.has(ns)) return ns;
    model.prefixes = { ...model.prefixes, ex: 'http://example.org/' };
    return 'http://example.org/';
  }
  async function addShape() {
    const ns = baseNs();
    const taken = new Set(model.shapes.map((s) => s.iri));
    let n = 1;
    let iri;
    do {
      iri = `${ns}Shape${n > 1 ? n : ''}`;
      n++;
    } while (taken.has(iri));
    const id = ++_seq;
    model.shapes = [
      ...model.shapes,
      { _id: id, iri, declared: true, targets: [{ kind: 'class', value: '' }], properties: [] },
    ];
    // In a paged or filtered list the new shape could land off screen; pin it
    // so it is shown regardless, then bring it into view for naming.
    pinnedIds = new Set([...pinnedIds, id]);
    listVersion++;
    touch();
    report();
    await tick();
    const card = builderEl?.querySelector(`[data-shape-id="${id}"]`);
    card?.scrollIntoView?.({ block: 'nearest' });
    card?.querySelector('.name-input')?.focus();
  }
  function deleteShape(shape) {
    const i = model.shapes.indexOf(shape);
    if (i < 0) return;
    model.shapes.splice(i, 1);
    if (pinnedIds.has(shape._id)) {
      pinnedIds.delete(shape._id);
      pinnedIds = new Set(pinnedIds);
    }
    listVersion++;
    touch();
    report();
  }
  function addTarget(shape) {
    shape.targets = [...shape.targets, { kind: 'class', value: '' }];
    touch();
  }
  function removeTarget(shape, i) {
    shape.targets.splice(i, 1);
    touch();
  }
  // Quick-start property templates — the common shapes an author reaches for,
  // so adding a property is a one-click choice with sensible constraints rather
  // than an empty string field. `make()` returns the constraint object `c`.
  const PROPERTY_TEMPLATES = [
    { id: 'text', icon: Type, _vt: 'literal', make: () => ({ datatype: XSD + 'string' }) },
    { id: 'requiredText', icon: Type, _vt: 'literal', make: () => ({ datatype: XSD + 'string', minCount: 1 }) },
    { id: 'number', icon: Hash, _vt: 'literal', make: () => ({ datatype: XSD + 'integer' }) },
    { id: 'date', icon: Calendar, _vt: 'literal', make: () => ({ datatype: XSD + 'date' }) },
    { id: 'relation', icon: Link2, _vt: 'class', make: () => ({ class: '', nodeKind: SH + 'IRI' }) },
    { id: 'enumeration', icon: ListChecks, _vt: 'any', make: () => ({ in: [] }) },
  ];

  function addProperty(shape, tpl) {
    const t = tpl || PROPERTY_TEMPLATES[0];
    // The new row goes at the end, which a collapsed list would hide.
    if (!showAllPropsFor[shape._id]) showAllPropsFor = { ...showAllPropsFor, [shape._id]: true };
    shape.properties = [
      ...shape.properties,
      { _id: ++_seq, _vt: t._vt, path: '', c: t.make() },
    ];
    touch();
  }
  function removeProperty(shape, i) {
    shape.properties.splice(i, 1);
    touch();
  }

  let expanded = {}; // property _id → advanced section open
  function toggleAdvanced(id) {
    expanded = { ...expanded, [id]: !expanded[id] };
  }

  // Which shape's "add property" menu is open (by _id), and whether the
  // relation-types legend is expanded.
  let addMenuFor = null;
  let showHelp = false;

  // ── Per-shape "Used by" ────────────────────────────────────────────────────
  // Bindings are graph-wide, so every shape shares the applied-to set; we still
  // render it per shape so the answer to "where does THIS shape run?" is local.
  /**
   * A usage target is EITHER a bare IRI string OR an object the parent has
   * already resolved — `{ iri, label?, datasetId? }` (`target` is accepted for
   * `iri`, `name` for `label`). Anything the object doesn't carry we derive from
   * the IRI, so the line stays correct whichever shape the parent sends.
   *
   * The derived label is a last resort: an IRI path segment is a dataset *id*,
   * not its name, and shortenIRI keeps the namespace that a bare local-name
   * truncator used to throw away. The full IRI stays in the title=.
   */
  function usageIri(u) {
    if (typeof u === 'string') return u;
    return String(u?.iri ?? u?.target ?? '');
  }
  function parseUsageTarget(u) {
    const iri = usageIri(u);
    const given = u && typeof u === 'object' ? u : null;
    const g = iri.match(/\/dataset\/([^/]+)\/graphs\/(.+)$/);
    const d = g ? null : iri.match(/\/dataset\/([^/]+)$/);
    const datasetId = given?.datasetId ?? (g ? g[1] : d ? d[1] : null);
    const label =
      given?.label || given?.name ||
      (g ? `${g[1]} / ${g[2]}` : d ? d[1] : shortenIRI(iri));
    return { iri, datasetId, label };
  }
  // Live instance count for a class target in the current dataset scope (only
  // available in dataset mode, where modelContext carries per-class counts).
  function classCountOf(iri) {
    if (!iri || !modelContext) return null;
    const hit = (modelContext.classes || []).find((c) => c.iri === iri);
    return hit && hit.count != null ? hit.count : null;
  }

  const STD_SEVERITIES = [SEVERITY_VIOLATION, SEVERITY_WARNING, SEVERITY_INFO];

  // Compact summary of logical operators on a shape, e.g. "or(2) not(1)".
  function logicSummary(logic) {
    const parts = [];
    for (const op of ['and', 'or', 'xone', 'not']) {
      if (logic?.[op]?.length) parts.push(`sh:${op}(${logic[op].length})`);
    }
    return parts.join(' ');
  }

  function sevClass(severity) {
    if (severity === SEVERITY_WARNING) return 'chip-sev-warning';
    if (severity === SEVERITY_INFO) return 'chip-sev-info';
    if (severity === SEVERITY_VIOLATION) return 'chip-sev-violation';
    return '';
  }

  // Read-only target chip text, e.g. "targets ex:Person".
  function targetChipText(tgt, t, disp) {
    const v = disp(tgt.value);
    const key = {
      class: 'targetsClass',
      node: 'targetsNode',
      subjectsOf: 'targetsSubjectsOf',
      objectsOf: 'targetsObjectsOf',
    }[tgt.kind] || 'targetsClass';
    return t(`components.shapeBuilder.${key}`, { values: { value: v } });
  }
  function targetTitle(tgt) {
    const prop = { class: 'sh:targetClass', node: 'sh:targetNode', subjectsOf: 'sh:targetSubjectsOf', objectsOf: 'sh:targetObjectsOf' }[tgt.kind];
    return `${prop} <${tgt.value}>`;
  }

  // Explicit cardinality summary for the property header ("0..1", "2..*").
  // Omitted when the "required" chip already says it all (1..*).
  function cardText(c) {
    if (c.minCount == null && c.maxCount == null) return '';
    if (c.maxCount == null && (c.minCount ?? 0) <= 1) return '';
    return `${c.minCount ?? 0}..${c.maxCount ?? '*'}`;
  }
  function cardTitle(c) {
    const parts = [];
    if (c.minCount != null) parts.push(`sh:minCount ${c.minCount}`);
    if (c.maxCount != null) parts.push(`sh:maxCount ${c.maxCount}`);
    return parts.join(' · ');
  }

  /**
   * Labelled constraint chips for a property row. In editable mode the
   * value-type + cardinality constraints have dedicated controls, so they are
   * skipped (`includeType=false`); read-only rows show everything. Each chip
   * carries the raw SHACL in its tooltip.
   */
  function constraintChips(p, includeType, t, disp) {
    // Chips never wrap, so an IRI disp() could not shorten has to be cut here or
    // it pushes the whole property row sideways. The chip's title= keeps the
    // full IRI.
    const dispChip = (iri) => trunc(disp(iri), 40);
    const L = (k) => t(`components.shapeBuilder.${k}`);
    const c = p.c || {};
    const out = [];
    if (includeType) {
      if (c.datatype) out.push({ cls: 'chip-type', label: L('chipDatatype'), value: dispChip(c.datatype), title: `sh:datatype <${c.datatype}>` });
      if (c.class) out.push({ cls: 'chip-type', label: L('chipClass'), value: dispChip(c.class), title: `sh:class <${c.class}>` });
      if (c.nodeKind) out.push({ cls: 'chip-type', label: L('chipKind'), value: shortLocal(c.nodeKind), title: `sh:nodeKind <${c.nodeKind}>` });
    }
    if (c.minInclusive != null) out.push({ cls: 'chip-range', label: L('chipMin'), value: String(c.minInclusive), title: `sh:minInclusive ${c.minInclusive}` });
    if (c.maxInclusive != null) out.push({ cls: 'chip-range', label: L('chipMax'), value: String(c.maxInclusive), title: `sh:maxInclusive ${c.maxInclusive}` });
    if (c.minExclusive != null) out.push({ cls: 'chip-range', label: L('chipMin'), value: `> ${c.minExclusive}`, title: `sh:minExclusive ${c.minExclusive}` });
    if (c.maxExclusive != null) out.push({ cls: 'chip-range', label: L('chipMax'), value: `< ${c.maxExclusive}`, title: `sh:maxExclusive ${c.maxExclusive}` });
    if (c.minLength != null) out.push({ cls: 'chip-range', label: L('chipLength'), value: `≥ ${c.minLength}`, title: `sh:minLength ${c.minLength}` });
    if (c.maxLength != null) out.push({ cls: 'chip-range', label: L('chipLength'), value: `≤ ${c.maxLength}`, title: `sh:maxLength ${c.maxLength}` });
    if (c.pattern) out.push({ cls: 'chip-str', label: L('chipPattern'), value: trunc(c.pattern + (c.flags ? ` /${c.flags}` : ''), 28), title: `sh:pattern "${c.pattern}"${c.flags ? ` · sh:flags "${c.flags}"` : ''}` });
    if (c.in && c.in.length) {
      const vals = c.in.map((it) => (it.type === 'iri' ? disp(it.value) : `"${it.value}"`));
      out.push({ cls: 'chip-str', label: L('chipIn'), value: trunc(vals.join(', '), 36), title: `sh:in (${vals.join(' ')})` });
    }
    if (c.hasValue) out.push({ cls: 'chip-str', label: L('chipEquals'), value: c.hasValue.type === 'iri' ? dispChip(c.hasValue.value) : trunc(`"${c.hasValue.value}"`, 36), title: `sh:hasValue ${c.hasValue.type === 'iri' ? `<${c.hasValue.value}>` : `"${c.hasValue.value}"`}` });
    if (c.languageIn && c.languageIn.length) out.push({ cls: 'chip-str', label: L('chipLang'), value: c.languageIn.join(' '), title: `sh:languageIn (${c.languageIn.join(' ')})` });
    if (c.uniqueLang) out.push({ cls: 'chip-str', label: '', value: L('chipUniqueLang'), title: 'sh:uniqueLang true' });
    if (c.node) out.push({ cls: 'chip-shape', label: L('chipShape'), value: dispChip(c.node), title: `sh:node <${c.node}>` });
    if (p.logic) {
      for (const op of ['and', 'or', 'xone', 'not']) {
        const n = p.logic[op]?.length;
        if (n) out.push({ cls: 'chip-shape', label: '', value: `sh:${op}(${n})`, title: `sh:${op} — ${n}` });
      }
    }
    if (p.qualified) out.push({ cls: 'chip-shape', label: '', value: 'qualified', title: 'sh:qualifiedValueShape' });
    if (p.severity) out.push({ cls: `chip-sev ${sevClass(p.severity)}`, label: L('chipSeverity'), value: shortLocal(p.severity), title: `sh:severity <${p.severity}>` });
    return out;
  }
  function trunc(s, n) {
    return s.length > n ? s.slice(0, n - 1) + '…' : s;
  }
  function dtValue(iri, disp) {
    // Normalize the common datatype namespaces even when their prefix isn't
    // declared, so the picker matches an option instead of showing blank.
    let c = disp(iri);
    if (iri && iri.startsWith(XSD)) c = 'xsd:' + iri.slice(XSD.length);
    else if (iri && iri.startsWith(RDF)) c = 'rdf:' + iri.slice(RDF.length);
    return DATATYPES.includes(c) ? c : c || 'xsd:string';
  }

  // Parse the free-text enum / language inputs into model values.
  function setEnum(p, text) {
    const toks = (text || '').match(/"[^"]*"(@[\w-]+)?|\S+/g) || [];
    const vals = toks.map((tok) => {
      const lit = tok.match(/^"([^"]*)"(?:@([\w-]+))?$/);
      if (lit) return { type: 'literal', value: lit[1], ...(lit[2] ? { lang: lit[2] } : {}) };
      return { type: 'iri', value: expand(tok) };
    });
    if (vals.length) p.c.in = vals;
    else delete p.c.in;
    touch();
  }
  function setLangs(p, text) {
    const langs = (text || '').split(/[\s,]+/).filter(Boolean);
    if (langs.length) p.c.languageIn = langs;
    else delete p.c.languageIn;
    touch();
  }
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<!-- svelte-ignore a11y_click_events_have_key_events -->
<div class="builder" bind:this={builderEl} on:click={() => (addMenuFor = null)}>
  {#if loading}
    <div class="state"><FileCode size={20} /> {$i18nT('system.loading')}</div>
  {:else if parsing}
    <div class="state" role="status"><FileCode size={20} /> {$i18nT('components.shapeBuilder.parsingLarge', { values: { size: formatBytes(parsingSize) } })}</div>
  {:else if model.parseError}
    <div class="state state-warn">
      <!-- eslint-disable-next-line svelte/no-at-html-tags -- $tHtml escapes values, sanitizes markup -->
      <AlertTriangle size={18} /> {@html $tHtml('components.shapeBuilder.parseError')}
    </div>
  {:else}
    {#if model.hasUnsupported}
      <div class="banner">
        <Lock size={14} />
        <!-- eslint-disable-next-line svelte/no-at-html-tags -- $tHtml escapes values, sanitizes markup -->
        <span>{@html $tHtml('components.shapeBuilder.preservedBanner')}</span>
      </div>
    {/if}

    <!-- Relation / value / target legend — plain-language help, collapsed by default. -->
    {#if editable}
      <div class="legend">
        <button class="legend-toggle" class:open={showHelp} on:click={() => (showHelp = !showHelp)} aria-expanded={showHelp}>
          <HelpCircle size={13} /> {$i18nT('components.shapeBuilder.helpToggle')}
          <ChevronDown size={13} class="legend-chev" />
        </button>
        {#if showHelp}
          <div class="legend-body">
            <div class="legend-col">
              <h5>{$i18nT('components.shapeBuilder.helpTargetsTitle')}</h5>
              <dl>
                <dt>sh:targetClass</dt><dd>{$i18nT('components.shapeBuilder.helpTargetClass')}</dd>
                <dt>sh:targetNode</dt><dd>{$i18nT('components.shapeBuilder.helpTargetNode')}</dd>
                <dt>sh:targetSubjectsOf</dt><dd>{$i18nT('components.shapeBuilder.helpTargetSubjectsOf')}</dd>
                <dt>sh:targetObjectsOf</dt><dd>{$i18nT('components.shapeBuilder.helpTargetObjectsOf')}</dd>
              </dl>
            </div>
            <div class="legend-col">
              <h5>{$i18nT('components.shapeBuilder.helpValuesTitle')}</h5>
              <dl>
                <dt>{$i18nT('components.shapeBuilder.valueLiteral')}</dt><dd>{$i18nT('components.shapeBuilder.helpValueLiteral')}</dd>
                <dt>{$i18nT('components.shapeBuilder.valueClass')}</dt><dd>{$i18nT('components.shapeBuilder.helpValueClass')}</dd>
                <dt>IRI</dt><dd>{$i18nT('components.shapeBuilder.helpValueIri')}</dd>
                <dt>{$i18nT('components.shapeBuilder.valueBlankNode')}</dt><dd>{$i18nT('components.shapeBuilder.helpValueBlank')}</dd>
              </dl>
            </div>
            <div class="legend-col">
              <h5>{$i18nT('components.shapeBuilder.helpRelationsTitle')}</h5>
              <dl>
                <dt>sh:node</dt><dd>{$i18nT('components.shapeBuilder.helpRelationNode')}</dd>
                <dt>sh:qualifiedValueShape</dt><dd>{$i18nT('components.shapeBuilder.helpRelationQualified')}</dd>
                <dt>sh:class</dt><dd>{$i18nT('components.shapeBuilder.helpRelationClass')}</dd>
              </dl>
            </div>
          </div>
        {/if}
      </div>
    {/if}

    {#if model.shapes.length === 0}
      <div class="state empty">
        <FileCode size={30} strokeWidth={1.2} />
        <h4>{$i18nT('components.shapeBuilder.emptyTitle')}</h4>
        <p>{$i18nT('components.shapeBuilder.emptyHint')}</p>
        {#if editable}<button class="btn" on:click={addShape}><Plus size={14} /> {$i18nT('components.shapeBuilder.addNodeShape')}</button>{/if}
      </div>
    {/if}

    {#if windowed && model.shapes.length > 0}
      <div class="list-tools">
        <div class="filter-box">
          <Search size={13} />
          <input
            type="search"
            class="filter-input"
            bind:value={filterInput}
            on:input={onFilterInput}
            on:keydown={(e) => { if (e.key === 'Escape' && filterInput) { e.preventDefault(); clearFilter(); } }}
            placeholder={$i18nT('components.shapeBuilder.filterPlaceholder')}
            aria-label={$i18nT('components.shapeBuilder.filterPlaceholder')}
          />
          {#if filterInput}<button class="icon-btn" on:click={clearFilter} title={$i18nT('components.shapeBuilder.clearFilter')} aria-label={$i18nT('components.shapeBuilder.clearFilter')}><X size={12} /></button>{/if}
        </div>
        <span class="list-count" aria-live="polite">
          {#if filterActive}
            {$i18nT('components.shapeBuilder.shapesShownFiltered', { values: { shown: visibleShapes.length, matched: matched.length, total: model.shapes.length } })}
          {:else}
            {$i18nT('components.shapeBuilder.shapesShown', { values: { shown: visibleShapes.length, total: model.shapes.length } })}
          {/if}
        </span>
      </div>
      {#if filterActive && matched.length === 0}
        <div class="state">{$i18nT('components.shapeBuilder.noShapesMatch', { values: { query: shapeFilter.trim() } })}</div>
      {/if}
    {/if}

    {#each visibleShapes as shape (shape._id)}
      <article class="shape" class:ro={!editable} data-shape-id={shape._id}>
        <header class="shape-head">
          <div class="shape-title-row">
            <span class="kind-tag" title={$i18nT('components.shapeBuilder.nodeShapeBadge')}>
              <Box size={11} /> {$i18nT('components.shapeBuilder.nodeShapeBadge')}
            </span>
            {#if editable}
              <input
                class="iri-input name-input"
                value={disp(shape.iri)}
                on:change={(e) => { shape.iri = expand(e.currentTarget.value); touch(); }}
                title={$i18nT('components.shapeBuilder.shapeIriTitle')}
              />
            {:else}
              <span class="shape-name" title={shape.iri}>{shape.name || disp(shape.iri)}</span>
            {/if}
            {#if shape.name && editable}
              <span class="shape-alias" title="sh:name">{shape.name}</span>
            {/if}
            <span class="spacer"></span>
            {#if shape.severity}
              <span class="chip chip-sev {sevClass(shape.severity)}" title={`sh:severity <${shape.severity}>`}>
                {$i18nT('components.shapeBuilder.chipSeverity')} {shortLocal(shape.severity)}
              </span>
            {/if}
            {#if !editable && shape.closed}
              <span class="chip chip-closed" title={$i18nT('components.shapeBuilder.closedTitle')}><Lock size={10} /> {$i18nT('components.shapeBuilder.closed')}</span>
            {/if}
            {#if shape.hasUnsupported}
              <span class="chip chip-adv" title={$i18nT('components.shapeBuilder.preservedTitle')}><AlertTriangle size={10} /> {$i18nT('components.shapeBuilder.advanced')}</span>
            {/if}
            {#if editable}
              <label class="mini-toggle" title={$i18nT('components.shapeBuilder.closedTitle')}>
                <input type="checkbox" checked={!!shape.closed} on:change={(e) => { if (e.currentTarget.checked) shape.closed = true; else delete shape.closed; touch(); }} />
                <Lock size={11} /> {$i18nT('components.shapeBuilder.closed')}
              </label>
              <button class="icon-btn danger" on:click={() => deleteShape(shape)} title={$i18nT('components.shapeBuilder.deleteShape')}><Trash2 size={14} /></button>
            {/if}
          </div>

          <!-- Targets -->
          <div class="targets">
            <span class="micro-label">{$i18nT('components.shapeBuilder.targetsLabel')}</span>
            {#if editable}
              {#each shape.targets as tgt, ti}
                <div class="target-row">
                  <Select
                    class="sb-sel"
                    size="sm"
                    bind:value={tgt.kind}
                    on:change={touch}
                    title={$i18nT('components.shapeBuilder.targetSelector')}
                    options={[{ value: 'class', label: $i18nT('components.shapeBuilder.targetClass') }, { value: 'node', label: $i18nT('components.shapeBuilder.targetNode') }, { value: 'subjectsOf', label: $i18nT('components.shapeBuilder.targetSubjectsOf') }, { value: 'objectsOf', label: $i18nT('components.shapeBuilder.targetObjectsOf') }]}
                  />
                  <Combobox
                    class="sb-grow"
                    suggestions={tgt.kind === 'class' ? classSuggestions : propSuggestions}
                    value={disp(tgt.value)}
                    placeholder={tgt.kind === 'class' ? 'ex:SomeClass' : 'ex:someProperty'}
                    on:change={(e) => { tgt.value = expand(e.detail); touch(); }}
                  />
                  <button class="icon-btn" on:click={() => removeTarget(shape, ti)} title={$i18nT('components.shapeBuilder.removeTarget')}><Trash2 size={12} /></button>
                  {#if tgt.kind === 'class'}
                    {@const n = classCountOf(tgt.value)}
                    {#if n != null}<span class="count-chip" title={$i18nT('components.shapeBuilder.matchingInstancesTitle')}>{$i18nT('components.shapeBuilder.matchingInstances', { values: { count: n } })}</span>{/if}
                  {/if}
                </div>
              {/each}
            {:else}
              {#each shape.targets as tgt}
                <span class="target-chip" title={targetTitle(tgt)}>
                  {#if tgt.kind === 'class'}<Target size={11} />{:else}<Crosshair size={11} />{/if}
                  {targetChipText(tgt, $i18nT, disp)}
                </span>
              {/each}
            {/if}
            {#if shape.logic}
              <span class="target-chip" title={logicSummary(shape.logic)}>{logicSummary(shape.logic)}</span>
            {/if}
            {#if editable}
              <button class="btn btn-xs btn-ghost add-target" on:click={() => addTarget(shape)}><Plus size={11} /> {$i18nT('components.shapeBuilder.target')}</button>
            {/if}
          </div>

          <!-- Used by — the datasets/graphs the shape graph (and thus this shape) runs against. -->
          {#if usageTargets.length}
            <div class="usage">
              <span class="usage-label"><Link2 size={11} /> {$i18nT('components.shapeBuilder.usedByLabel')}</span>
              {#each usageTargets.slice(0, 8) as u}
                {@const ut = parseUsageTarget(u)}
                {#if ut.datasetId}
                  <Link to={`/datasets/${ut.datasetId}`} class="usage-link" title={ut.iri}><Database size={10} /> {ut.label}</Link>
                {:else}
                  <span class="usage-chip" title={ut.iri}>{ut.label}</span>
                {/if}
              {/each}
              {#if usageTargets.length > 8}<span class="usage-chip">+{usageTargets.length - 8}</span>{/if}
            </div>
          {/if}
        </header>

        <!-- Properties -->
        <div class="props">
          {#if shape.properties.length}
            <div class="props-head">
              <span class="micro-label">{$i18nT('components.shapeBuilder.propertiesLabel')} ({shape.properties.length})</span>
            </div>
          {/if}
          {#each shownProps(shape, showAllPropsFor, windowed) as p, pi (p._id)}
            {@const chips = constraintChips(p, !editable, $i18nT, disp)}
            <div class="prop" class:complex={p.hasUnsupported}>
              <!-- Line 1: path + name, cardinality summary right-aligned -->
              <div class="prop-line1">
                {#if editable && !p.pathExpr}
                  <Combobox
                    class="sb-path"
                    suggestions={propSuggestions}
                    value={disp(p.path)}
                    placeholder="ex:propertyPath"
                    on:change={(e) => { p.path = expand(e.detail); touch(); }}
                    title={$i18nT('components.shapeBuilder.propertyPathTitle')}
                  />
                {:else}
                  <span class="ro-path" title={p.pathExpr ? $i18nT('components.shapeBuilder.propertyPathTitle') : (p.path || '')}>
                    {p.pathExpr ? renderPath(p.pathExpr, curie) : disp(p.path)}
                  </span>
                {/if}
                {#if p.name}<span class="prop-name" title="sh:name">{p.name}</span>{/if}
                <span class="spacer"></span>
                {#if (p.c.minCount || 0) >= 1}
                  <span class="chip chip-card" title={`sh:minCount ${p.c.minCount}`}>{$i18nT('components.shapeBuilder.required')}</span>
                {/if}
                {#if cardText(p.c)}
                  <span class="chip chip-card" title={cardTitle(p.c)}>{cardText(p.c)}</span>
                {/if}
                {#if p.hasUnsupported}
                  <span class="chip chip-adv" title={$i18nT('components.shapeBuilder.preservedTitle')}><AlertTriangle size={10} /> {$i18nT('components.shapeBuilder.advanced')}</span>
                {/if}
                {#if editable}
                  <button class="icon-btn" class:active={expanded[p._id]} on:click={() => toggleAdvanced(p._id)} title={$i18nT('components.shapeBuilder.moreConstraints')}>
                    <SlidersHorizontal size={13} />
                  </button>
                  <button class="icon-btn danger" on:click={() => removeProperty(shape, pi)} title={$i18nT('components.shapeBuilder.removeProperty')}><Trash2 size={13} /></button>
                {/if}
              </div>

              <!-- Line 2: typed controls (edit) + labelled constraint chips -->
              {#if editable || chips.length || p.message}
              <div class="prop-line2">
                {#if editable}
                  <div class="ctl-group">
                    <span class="ctl-label">{$i18nT('components.shapeBuilder.valueGroupLabel')}</span>
                    <Select class="sb-sel" size="sm" bind:value={p._vt} on:change={() => applyValueType(p)} title={$i18nT('components.shapeBuilder.valueType')}
                      options={[{ value: 'any', label: $i18nT('components.shapeBuilder.valueAny') }, { value: 'literal', label: $i18nT('components.shapeBuilder.valueLiteral') }, { value: 'class', label: $i18nT('components.shapeBuilder.valueClass') }, { value: 'iri', label: 'IRI' }, { value: 'blank', label: $i18nT('components.shapeBuilder.valueBlankNode') }]} />
                    {#if p._vt === 'literal'}
                      <Select class="sb-sel" size="sm" value={dtValue(p.c.datatype, disp)} on:change={(e) => { p.c.datatype = expand(e.detail); touch(); }} title={$i18nT('components.shapeBuilder.datatype')} options={DATATYPES} />
                    {:else if p._vt === 'class'}
                      <Combobox class="sb-grow" suggestions={classSuggestions} value={disp(p.c.class)} placeholder="ex:SomeClass" on:change={(e) => setIri(p.c, 'class', e.detail)} title={$i18nT('components.shapeBuilder.requiredClassTitle')} />
                    {/if}
                    <span class="ctl-hint" title={$i18nT(`components.shapeBuilder.vtHint.${p._vt}`)}>{$i18nT(`components.shapeBuilder.vtHint.${p._vt}`)}</span>
                  </div>
                  <div class="ctl-group">
                    <span class="ctl-label">{$i18nT('components.shapeBuilder.cardinalityGroupLabel')}</span>
                    <label class="mini-toggle" title={$i18nT('components.shapeBuilder.requiredTitle')}>
                      <input type="checkbox" checked={(p.c.minCount || 0) >= 1} on:change={(e) => toggleRequired(p, e.currentTarget.checked)} /> {$i18nT('components.shapeBuilder.required')}
                    </label>
                    <label class="mini-toggle" title={$i18nT('components.shapeBuilder.singleTitle')}>
                      <input type="checkbox" checked={p.c.maxCount === 1} on:change={(e) => toggleSingle(p, e.currentTarget.checked)} /> {$i18nT('components.shapeBuilder.single')}
                    </label>
                  </div>
                {/if}
                {#each chips as ch}
                  <span class="chip {ch.cls}" title={ch.title}>{#if ch.label}<b class="chip-key">{ch.label}</b>{/if}{ch.value}</span>
                {/each}
                {#if !editable && p.message}<span class="ro-msg" title={p.message}>“{p.message}”</span>{/if}
              </div>
              {/if}

              {#if editable && expanded[p._id]}
                <div class="adv">
                  <div class="adv-section-label">{$i18nT('components.shapeBuilder.advSectionCardinalityRange')}</div>
                  <div class="adv-grid">
                    <label>{$i18nT('components.shapeBuilder.minCount')}<input type="number" min="0" value={p.c.minCount ?? ''} on:change={(e) => setNum(p.c, 'minCount', e.currentTarget.value)} /></label>
                    <label>{$i18nT('components.shapeBuilder.maxCount')}<input type="number" min="0" value={p.c.maxCount ?? ''} on:change={(e) => setNum(p.c, 'maxCount', e.currentTarget.value)} /></label>
                    {#if p._vt === 'iri' || p._vt === 'blank' || p._vt === 'any'}
                      <label class="wide">{$i18nT('components.shapeBuilder.nodeKindLabel')}
                        <Select size="sm" value={p.c.nodeKind || ''} on:change={(e) => setStr(p.c, 'nodeKind', e.detail)}
                          options={[{ value: '', label: $i18nT('components.shapeBuilder.anyParen') }, ...NODE_KINDS.map((nk) => ({ value: nk.v, label: nk.label }))]} />
                      </label>
                    {/if}
                    <label>{$i18nT('components.shapeBuilder.minInclusive')}<input value={p.c.minInclusive ?? ''} on:change={(e) => setStr(p.c, 'minInclusive', e.currentTarget.value)} /></label>
                    <label>{$i18nT('components.shapeBuilder.maxInclusive')}<input value={p.c.maxInclusive ?? ''} on:change={(e) => setStr(p.c, 'maxInclusive', e.currentTarget.value)} /></label>
                    <label>{$i18nT('components.shapeBuilder.minExclusive')}<input value={p.c.minExclusive ?? ''} on:change={(e) => setStr(p.c, 'minExclusive', e.currentTarget.value)} /></label>
                    <label>{$i18nT('components.shapeBuilder.maxExclusive')}<input value={p.c.maxExclusive ?? ''} on:change={(e) => setStr(p.c, 'maxExclusive', e.currentTarget.value)} /></label>
                    <label>{$i18nT('components.shapeBuilder.minLength')}<input type="number" min="0" value={p.c.minLength ?? ''} on:change={(e) => setNum(p.c, 'minLength', e.currentTarget.value)} /></label>
                    <label>{$i18nT('components.shapeBuilder.maxLength')}<input type="number" min="0" value={p.c.maxLength ?? ''} on:change={(e) => setNum(p.c, 'maxLength', e.currentTarget.value)} /></label>
                    <label class="wide">{$i18nT('components.shapeBuilder.pattern')}<input value={p.c.pattern ?? ''} placeholder="^[A-Z]{'{2}'}$" on:change={(e) => setStr(p.c, 'pattern', e.currentTarget.value)} /></label>
                    <label>{$i18nT('components.shapeBuilder.flags')}<input value={p.c.flags ?? ''} placeholder="i" on:change={(e) => setStr(p.c, 'flags', e.currentTarget.value)} /></label>
                    <label class="wide">{$i18nT('components.shapeBuilder.nodeShapeLabel')}<Combobox suggestions={classSuggestions} value={disp(p.c.node)} placeholder="ex:AddressShape" on:change={(e) => setIri(p.c, 'node', e.detail)} /></label>
                  </div>

                  <div class="adv-section-label">{$i18nT('components.shapeBuilder.advSectionStringEnum')}</div>
                  <div class="adv-grid">
                    <label class="wide">{$i18nT('components.shapeBuilder.allowedValues')}
                      <input value={(p.c.in || []).map((it) => (it.type === 'iri' ? disp(it.value) : `"${it.value}"`)).join(' ')}
                        placeholder={$i18nT('components.shapeBuilder.allowedValuesPlaceholder')}
                        on:change={(e) => setEnum(p, e.currentTarget.value)} />
                    </label>
                    <label class="wide">{$i18nT('components.shapeBuilder.languages')}
                      <input value={(p.c.languageIn || []).join(' ')} placeholder="en nl"
                        on:change={(e) => setLangs(p, e.currentTarget.value)} />
                    </label>
                    <label class="check-wide"><input type="checkbox" checked={!!p.c.uniqueLang} on:change={(e) => { if (e.currentTarget.checked) p.c.uniqueLang = true; else delete p.c.uniqueLang; touch(); }} /> {$i18nT('components.shapeBuilder.uniqueLanguage')}</label>
                  </div>

                  <div class="adv-section-label">{$i18nT('components.shapeBuilder.advSectionMetadata')}</div>
                  <div class="adv-grid">
                    <label class="wide">{$i18nT('components.shapeBuilder.labelName')}<input value={p.name ?? ''} on:change={(e) => setStr(p, 'name', e.currentTarget.value)} /></label>
                    <label>{$i18nT('components.shapeBuilder.severity')}
                      <Select size="sm" value={p.severity ?? ''} on:change={(e) => setStr(p, 'severity', e.detail)}
                        options={[
                          { value: '', label: $i18nT('components.shapeBuilder.severityInherit') },
                          { value: SEVERITY_VIOLATION, label: $i18nT('components.shapeBuilder.severityViolation') },
                          { value: SEVERITY_WARNING, label: $i18nT('components.shapeBuilder.severityWarning') },
                          { value: SEVERITY_INFO, label: $i18nT('components.shapeBuilder.severityInfo') },
                          ...(p.severity && !STD_SEVERITIES.includes(p.severity) ? [{ value: p.severity, label: shortLocal(p.severity) }] : []),
                        ]} />
                    </label>
                    <label class="full">{$i18nT('components.shapeBuilder.messageLabel')}<input value={p.message ?? ''} placeholder={$i18nT('components.shapeBuilder.messagePlaceholder')} on:change={(e) => setStr(p, 'message', e.currentTarget.value)} /></label>
                    <label class="full">{$i18nT('components.shapeBuilder.description')}<input value={p.description ?? ''} on:change={(e) => setStr(p, 'description', e.currentTarget.value)} /></label>
                  </div>
                </div>
              {/if}
            </div>
          {/each}
          {#if windowed && shape.properties.length > PROP_CAP && !showAllPropsFor[shape._id]}
            <div class="props-more">
              <button class="btn btn-xs btn-ghost" on:click={() => (showAllPropsFor = { ...showAllPropsFor, [shape._id]: true })}>
                {$i18nT('components.shapeBuilder.showAllProperties', { values: { count: shape.properties.length } })}
              </button>
            </div>
          {/if}
          {#if editable}
            <div class="props-foot">
              {#if shape.properties.length === 0}
                <span class="props-empty">{$i18nT('components.shapeBuilder.noPropertiesHint')}</span>
              {/if}
              <div class="add-prop">
                <button class="btn btn-sm add-prop-btn" class:active={addMenuFor === shape._id} on:click|stopPropagation={() => (addMenuFor = addMenuFor === shape._id ? null : shape._id)}>
                  <Plus size={13} /> {$i18nT('components.shapeBuilder.property')} <ChevronDown size={12} />
                </button>
                {#if addMenuFor === shape._id}
                  <!-- svelte-ignore a11y_no_static_element_interactions -->
                  <!-- svelte-ignore a11y_click_events_have_key_events -->
                  <div class="add-prop-menu" on:click|stopPropagation>
                    <div class="add-prop-title">{$i18nT('components.shapeBuilder.addPropertyTitle')}</div>
                    {#each PROPERTY_TEMPLATES as tpl}
                      {@const Icon = tpl.icon}
                      <button class="add-prop-item" on:click={() => { addProperty(shape, tpl); addMenuFor = null; }}>
                        <Icon size={14} />
                        <span class="add-prop-name">{$i18nT(`components.shapeBuilder.tpl.${tpl.id}`)}</span>
                        <span class="add-prop-what">{$i18nT(`components.shapeBuilder.tplWhat.${tpl.id}`)}</span>
                      </button>
                    {/each}
                  </div>
                {/if}
              </div>
            </div>
          {/if}
        </div>
      </article>
    {/each}

    {#if windowed && matched.length > shapeLimit}
      <div class="list-more">
        <button class="btn btn-sm btn-ghost" on:click={() => (shapeLimit += SHAPE_PAGE)}>
          {$i18nT('components.shapeBuilder.showMoreShapes', { values: { count: Math.min(SHAPE_PAGE, matched.length - shapeLimit), remaining: matched.length - shapeLimit } })}
        </button>
      </div>
    {/if}

    {#if editable && model.shapes.length > 0}
      <button class="btn btn-sm btn-ghost add-shape" on:click={addShape}><Plus size={14} /> {$i18nT('components.shapeBuilder.addNodeShape')}</button>
    {/if}
  {/if}
</div>

<style>
  .builder { display: flex; flex-direction: column; gap: 0.85rem; }
  .state { display: flex; align-items: center; justify-content: center; gap: 0.5rem; padding: 2rem; color: var(--ink-400); font-size: 0.88rem; }
  .state-warn { color: #92400e; }
  .empty { flex-direction: column; gap: 0.5rem; border: 1px dashed var(--line-soft); border-radius: 12px; }
  .empty h4 { margin: 0; color: var(--ink-700); }
  .empty p { margin: 0; text-align: center; max-width: 30rem; font-size: 0.84rem; }

  .banner { display: flex; align-items: flex-start; gap: 0.45rem; background: #fffbeb; border: 1px solid #fde68a; color: #92400e; border-radius: 10px; padding: 0.55rem 0.7rem; font-size: 0.8rem; line-height: 1.4; }

  .micro-label { font-size: 0.62rem; font-weight: 700; text-transform: uppercase; letter-spacing: 0.08em; color: var(--ink-400); flex-shrink: 0; }

  .shape { border: 1px solid var(--line-soft); border-radius: 12px; background: var(--bg-strong); overflow: hidden; box-shadow: var(--shadow-xs); }
  .shape.ro { background: var(--bg-soft); }
  .shape-head { display: flex; flex-direction: column; gap: 0.45rem; padding: 0.7rem 0.85rem 0.6rem; background: linear-gradient(180deg, var(--bg-soft), transparent); border-bottom: 1px solid var(--line-soft); }
  .shape-title-row { display: flex; align-items: center; gap: 0.5rem; flex-wrap: wrap; }
  .spacer { flex: 1; }
  .kind-tag { display: inline-flex; align-items: center; gap: 0.25rem; font-size: 0.62rem; font-weight: 700; text-transform: uppercase; letter-spacing: 0.07em; color: var(--brand-700); background: var(--brand-100); border: 1px solid var(--brand-200); padding: 2px 7px; border-radius: 6px; flex-shrink: 0; }

  .iri-input { font-family: 'IBM Plex Mono', monospace; font-size: 0.82rem; padding: 0.28rem 0.45rem; border: 1px solid var(--line-soft); border-radius: 7px; background: var(--bg-strong); color: var(--ink-800); min-width: 0; }
  .name-input { font-size: 0.92rem; font-weight: 600; flex: 1 1 200px; max-width: 26rem; }
  /* Flex sizing for migrated Select/Combobox in inline rows (child-scoped
     classes need :global to reach the trigger/input). */
  :global(.builder .sb-sel) { width: auto; flex: 0 0 auto; }
  :global(.builder .sb-grow) { flex: 1 1 140px; }
  /* The Combobox places its class on the <input> itself. */
  :global(.builder .sb-path) { flex: 1 1 180px; max-width: 24rem; font-family: 'IBM Plex Mono', monospace; font-weight: 600; }
  .iri-input:focus { outline: 2px solid var(--brand-200); outline-offset: -1px; }
  .shape-name { font-family: 'IBM Plex Mono', monospace; font-size: 0.95rem; font-weight: 700; color: var(--ink-900); overflow-wrap: anywhere; }
  .shape-alias { font-size: 0.78rem; color: var(--ink-500); font-style: italic; }

  .targets { display: flex; flex-wrap: wrap; align-items: center; gap: 0.4rem; }
  .target-row { display: inline-flex; align-items: center; gap: 0.3rem; }
  /* An IRI disp() could not shorten is one unbreakable token — without
     `anywhere` it would run straight out of the shape card. */
  .target-chip { display: inline-flex; align-items: center; gap: 0.3rem; font-size: 0.75rem; font-weight: 600; color: #1d4ed8; background: #dbeafe; padding: 2px 9px; border-radius: 999px; min-width: 0; max-width: 100%; overflow-wrap: anywhere; }

  .props { display: flex; flex-direction: column; }
  .props-head { padding: 0.55rem 0.85rem 0.1rem; }
  .props-foot { padding: 0.5rem 0.85rem 0.7rem; }
  .props-more { padding: 0.35rem 0.85rem 0; border-top: 1px solid var(--line-soft); }
  .list-tools { display: flex; align-items: center; gap: 0.6rem; flex-wrap: wrap; }
  .filter-box { display: flex; align-items: center; gap: 0.4rem; flex: 1 1 260px; max-width: 32rem; padding: 0.3rem 0.55rem; border: 1px solid var(--line-soft); border-radius: 8px; background: var(--bg-strong); color: var(--ink-400); }
  .filter-input { flex: 1; min-width: 0; border: none; outline: none; background: transparent; font-size: 0.82rem; color: var(--ink-800); }
  .list-count { font-size: 0.76rem; color: var(--ink-500); font-weight: 600; }
  .list-more { display: flex; justify-content: center; }
  .prop { border-top: 1px solid var(--line-soft); padding: 0.55rem 0.85rem 0.6rem; display: flex; flex-direction: column; gap: 0.35rem; transition: background 0.12s; }
  .prop:first-of-type { border-top: none; }
  .prop:hover { background: color-mix(in srgb, var(--brand-100) 28%, transparent); }
  .prop.complex { background: var(--bg-soft); }
  .prop-line1 { display: flex; align-items: center; gap: 0.5rem; flex-wrap: wrap; }
  .prop-line2 { display: flex; align-items: center; gap: 0.55rem; flex-wrap: wrap; min-height: 1.4rem; }
  .prop-name { font-size: 0.8rem; color: var(--ink-600); font-weight: 500; }
  .ctl-group { display: inline-flex; align-items: center; gap: 0.4rem; padding: 0.2rem 0.45rem; border: 1px dashed var(--line-soft); border-radius: 8px; }
  .ctl-label { font-size: 0.62rem; font-weight: 700; text-transform: uppercase; letter-spacing: 0.07em; color: var(--ink-400); }
  .mini-toggle { display: inline-flex; align-items: center; gap: 0.25rem; font-size: 0.74rem; color: var(--ink-600); white-space: nowrap; cursor: pointer; }
  .mini-toggle input { margin: 0; }

  .icon-btn { display: grid; place-items: center; width: 28px; height: 28px; border-radius: 7px; border: 1px solid var(--line-soft); background: var(--bg-strong); color: var(--ink-500); cursor: pointer; flex-shrink: 0; transition: background 0.12s, color 0.12s, border-color 0.12s; }
  .icon-btn:hover { background: var(--bg-soft); border-color: var(--line-strong); }
  .icon-btn:focus-visible { outline: 2px solid var(--brand-300); outline-offset: 1px; }
  .icon-btn.active { background: var(--brand-100); color: var(--brand-700); border-color: var(--brand-300); }
  .icon-btn.danger:hover { background: #fef2f2; color: #b91c1c; border-color: #fecaca; }

  .adv { margin-top: 0.25rem; padding: 0.55rem; background: var(--bg-soft); border: 1px solid var(--line-soft); border-radius: 9px; display: flex; flex-direction: column; gap: 0.5rem; }
  .adv-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(130px, 1fr)); gap: 0.45rem; }
  .adv-grid label { display: flex; flex-direction: column; gap: 0.18rem; font-size: 0.7rem; font-weight: 600; color: var(--ink-500); }
  .adv-grid label.wide { grid-column: span 2; }
  .adv-grid label.full { grid-column: 1 / -1; }
  .adv-grid label.check-wide { grid-column: span 2; flex-direction: row; align-items: center; gap: 0.35rem; }
  .adv-grid input { font-size: 0.8rem; padding: 0.28rem 0.4rem; border: 1px solid var(--line-soft); border-radius: 6px; background: var(--bg-strong); color: var(--ink-800); }

  .btn-xs { min-height: 0; font-size: 0.72rem; padding: 0.2rem 0.55rem; border-radius: 7px; }
  .add-target { align-self: center; }
  .add-shape { align-self: flex-start; }

  /* path + message in display mode */
  .ro-path { font-family: 'IBM Plex Mono', monospace; font-size: 0.84rem; color: var(--ink-800); font-weight: 700; overflow-wrap: anywhere; }
  .ro-msg { font-size: 0.74rem; color: var(--ink-400); font-style: italic; margin-left: auto; max-width: 18rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

  /* Constraint chips — one hue per constraint family (value-type green,
     cardinality violet, range amber, string blue, shape/logic pink). */
  .chip { display: inline-flex; align-items: center; gap: 0.28rem; font-size: 0.7rem; font-weight: 600; padding: 1.5px 8px; border-radius: 6px; white-space: nowrap; }
  .chip-key { font-weight: 700; opacity: 0.7; text-transform: uppercase; font-size: 0.6rem; letter-spacing: 0.04em; }
  .chip-card { background: #ede9fe; color: #5b21b6; }
  .chip-type { background: #dcfce7; color: #166534; }
  .chip-range { background: #fef3c7; color: #92400e; }
  .chip-str { background: #e0f2fe; color: #075985; }
  .chip-shape { background: #fce7f3; color: #9d174d; }
  .chip-sev { background: #f1f5f9; color: #475569; }
  .chip-sev-violation { background: #fee2e2; color: #991b1b; }
  .chip-sev-warning { background: #fef3c7; color: #92400e; }
  .chip-sev-info { background: #dbeafe; color: #1e40af; }
  .chip-adv { background: #fee2e2; color: #991b1b; }
  .chip-closed { background: #f1f5f9; color: #475569; }

  /* ── Relation/value/target legend ── */
  .legend { border: 1px solid var(--line-soft); border-radius: 10px; background: var(--bg-soft); overflow: hidden; }
  .legend-toggle { display: inline-flex; align-items: center; gap: 0.35rem; width: 100%; padding: 0.45rem 0.7rem; background: transparent; border: none; cursor: pointer; font-size: 0.78rem; font-weight: 600; color: var(--ink-600); }
  .legend-toggle:hover { color: var(--ink-800); }
  :global(.builder .legend-chev) { margin-left: auto; transition: transform 0.15s; }
  .legend-toggle.open :global(.legend-chev) { transform: rotate(180deg); }
  .legend-body { display: grid; grid-template-columns: repeat(auto-fit, minmax(200px, 1fr)); gap: 0.75rem 1.25rem; padding: 0.4rem 0.85rem 0.85rem; border-top: 1px solid var(--line-soft); }
  .legend-col h5 { margin: 0 0 0.35rem; font-size: 0.68rem; font-weight: 700; text-transform: uppercase; letter-spacing: 0.06em; color: var(--ink-400); }
  .legend-col dl { margin: 0; display: grid; grid-template-columns: auto; gap: 0.3rem; }
  .legend-col dt { font-family: 'IBM Plex Mono', monospace; font-size: 0.72rem; font-weight: 700; color: var(--brand-700); }
  .legend-col dd { margin: 0 0 0.25rem; font-size: 0.74rem; line-height: 1.35; color: var(--ink-600); }

  /* ── Per-shape "Used by" ── */
  .usage { display: flex; flex-wrap: wrap; align-items: center; gap: 0.35rem; margin-top: 0.15rem; }
  .usage-label { display: inline-flex; align-items: center; gap: 0.25rem; font-size: 0.62rem; font-weight: 700; text-transform: uppercase; letter-spacing: 0.07em; color: var(--ink-400); }
  :global(.builder .usage-link) { display: inline-flex; align-items: center; gap: 0.25rem; font-size: 0.72rem; font-weight: 600; font-family: 'IBM Plex Mono', monospace; color: #15803d; background: #f0fdf4; border: 1px solid #bbf7d0; padding: 1px 8px; border-radius: 999px; text-decoration: none; min-width: 0; max-width: 100%; overflow-wrap: anywhere; }
  :global(.builder .usage-link:hover) { border-color: #15803d; text-decoration: underline; }
  .usage-chip { font-size: 0.72rem; font-weight: 500; font-family: 'IBM Plex Mono', monospace; color: #15803d; background: #f0fdf4; border: 1px solid #bbf7d0; padding: 1px 8px; border-radius: 999px; max-width: 100%; overflow-wrap: anywhere; }
  .count-chip { font-size: 0.68rem; font-weight: 600; color: #0e7490; background: #ecfeff; border: 1px solid #a5f3fc; padding: 1px 7px; border-radius: 999px; white-space: nowrap; }

  /* ── Value-type hint ── */
  .ctl-hint { font-size: 0.68rem; color: var(--ink-400); font-style: italic; max-width: 15rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

  /* ── Advanced section headings ── */
  .adv-section-label { font-size: 0.62rem; font-weight: 700; text-transform: uppercase; letter-spacing: 0.07em; color: var(--ink-400); margin: 0.1rem 0 0.1rem; }
  .adv-section-label:not(:first-child) { margin-top: 0.35rem; }

  /* ── Add-property template menu ── */
  .props-empty { font-size: 0.76rem; color: var(--ink-400); margin-right: 0.5rem; }
  .add-prop { position: relative; display: inline-block; }
  .add-prop-btn { display: inline-flex; align-items: center; gap: 0.3rem; }
  .add-prop-menu { position: absolute; left: 0; bottom: calc(100% + 6px); z-index: 40; width: 320px; max-width: 88vw; background: var(--bg-strong); border: 1px solid var(--line-soft); border-radius: 10px; box-shadow: 0 12px 30px rgba(15,23,42,0.18); padding: 0.35rem; }
  .add-prop-title { font-size: 0.66rem; font-weight: 700; text-transform: uppercase; letter-spacing: 0.07em; color: var(--ink-400); padding: 0.35rem 0.45rem 0.25rem; }
  .add-prop-item { display: grid; grid-template-columns: auto 1fr; align-items: center; column-gap: 0.5rem; width: 100%; text-align: left; background: transparent; border: 1px solid transparent; border-radius: 8px; padding: 0.4rem 0.5rem; cursor: pointer; color: var(--ink-800); }
  .add-prop-item:hover { background: var(--bg-accent-soft, #f0fdfa); border-color: var(--brand-300, #7ED6D0); }
  .add-prop-name { font-size: 0.82rem; font-weight: 600; }
  .add-prop-what { grid-column: 2; font-size: 0.72rem; color: var(--ink-500); line-height: 1.3; }

  /* ---- Dark mode overrides (scoped rules out-specify global theme.css) ---- */
  :global(:is([data-theme="dark"], .dark)) .state-warn { color: #fcd34d; }
  :global(:is([data-theme="dark"], .dark)) .banner { background: rgba(245,158,11,0.12); border-color: rgba(245,158,11,0.35); color: #fcd34d; }
  :global(:is([data-theme="dark"], .dark)) .shape-head { background: linear-gradient(180deg, rgba(255,255,255,0.04), transparent); }
  :global(:is([data-theme="dark"], .dark)) .kind-tag { background: var(--brand-100); border-color: var(--brand-200); color: var(--brand-700); }
  :global(:is([data-theme="dark"], .dark)) .iri-input,
  :global(:is([data-theme="dark"], .dark)) .adv-grid input { background: var(--bg-soft); color: var(--ink-900); }
  :global(:is([data-theme="dark"], .dark)) .icon-btn { background: var(--bg-soft); color: var(--ink-500); }
  :global(:is([data-theme="dark"], .dark)) .icon-btn:hover { background: rgba(255,255,255,0.06); }
  :global(:is([data-theme="dark"], .dark)) .icon-btn.active { background: var(--brand-100); color: var(--brand-700); border-color: var(--brand-300); }
  :global(:is([data-theme="dark"], .dark)) .icon-btn.danger:hover { background: rgba(239,68,68,0.14); color: #fca5a5; border-color: rgba(239,68,68,0.4); }
  :global(:is([data-theme="dark"], .dark)) .target-chip { background: rgba(59,130,246,0.2); color: #93c5fd; }
  :global(:is([data-theme="dark"], .dark)) .prop:hover { background: rgba(255,255,255,0.04); }
  :global(:is([data-theme="dark"], .dark)) .prop.complex { background: rgba(255,255,255,0.03); }
  :global(:is([data-theme="dark"], .dark)) .adv { background: var(--bg-soft); }
  :global(:is([data-theme="dark"], .dark)) .chip-card { background: rgba(139,92,246,0.2); color: #c4b5fd; }
  :global(:is([data-theme="dark"], .dark)) .chip-type { background: rgba(16,185,129,0.18); color: #6ee7b7; }
  :global(:is([data-theme="dark"], .dark)) .chip-range { background: rgba(245,158,11,0.18); color: #fcd34d; }
  :global(:is([data-theme="dark"], .dark)) .chip-str { background: rgba(59,130,246,0.2); color: #93c5fd; }
  :global(:is([data-theme="dark"], .dark)) .chip-shape { background: rgba(236,72,153,0.2); color: #f9a8d4; }
  :global(:is([data-theme="dark"], .dark)) .chip-sev,
  :global(:is([data-theme="dark"], .dark)) .chip-closed { background: rgba(255,255,255,0.06); color: var(--ink-500); }
  :global(:is([data-theme="dark"], .dark)) .chip-sev-violation { background: rgba(239,68,68,0.18); color: #fca5a5; }
  :global(:is([data-theme="dark"], .dark)) .chip-sev-warning { background: rgba(245,158,11,0.18); color: #fcd34d; }
  :global(:is([data-theme="dark"], .dark)) .chip-sev-info { background: rgba(59,130,246,0.2); color: #93c5fd; }
  :global(:is([data-theme="dark"], .dark)) .chip-adv { background: rgba(239,68,68,0.18); color: #fca5a5; }
  :global(:is([data-theme="dark"], .dark)) .legend { background: var(--bg-soft); }
  :global(:is([data-theme="dark"], .dark)) .legend-col dt { color: var(--brand-700); }
  :global(:is([data-theme="dark"], .dark)) .usage-chip,
  :global(:is([data-theme="dark"], .dark) .builder .usage-link) { background: rgba(34,197,94,0.18); border-color: rgba(34,197,94,0.4); color: #86efac; }
  :global(:is([data-theme="dark"], .dark)) .count-chip { background: rgba(34,211,238,0.14); border-color: rgba(34,211,238,0.35); color: #67e8f9; }
  :global(:is([data-theme="dark"], .dark)) .add-prop-menu { background: var(--bg-strong); }
  :global(:is([data-theme="dark"], .dark)) .add-prop-item { color: var(--ink-800); }
  :global(:is([data-theme="dark"], .dark)) .add-prop-item:hover { background: var(--bg-accent-soft); border-color: var(--brand-300); }
</style>
