# Rigel Python prelude: a Postman-style `pm` API in Python on the same
# language-neutral JSON contract as the JavaScript engine. Runs inside the
# RustPython sandbox (no standard library); natives injected by the host:
#   _host(op, arg) -> value     host operations (send, probe, capture, ...)
#   _loads(str) / _dumps(obj)   JSON
#   _now_ms()                   wall clock
#   _input_json, _source        the ScriptInput and the user's source text
import sys

_modules = sys.modules
_input = _loads(_input_json)
_lines = _source.split("\n")
_info = _input["info"]
_vars = _input["variables"]
_req = _input["request"]
_tests = []
_console = []
_secrets = []
_flags = {"skip": False, "next": None, "has_next": False, "viz": None}
_SCRIPT = "<script>"
_pyprop = property


# ------------------------------------------------------------------ helpers
def _mask(text):
    for s in _secrets:
        if s:
            text = text.replace(s, "***")
    return text


def _s(v):
    if v is None:
        return ""
    if isinstance(v, str):
        return v
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, (dict, list, tuple)):
        return _dumps(v)
    return str(v)


def _fmt(v):
    if isinstance(v, str):
        r = _dumps(v)
    elif v is None:
        r = "None"
    elif isinstance(v, bool):
        r = "True" if v else "False"
    elif isinstance(v, (dict, list, tuple)):
        try:
            r = _dumps(v)
        except Exception:
            r = repr(v)
    elif callable(v):
        r = "<function>"
    else:
        r = repr(v)
    if len(r) > 200:
        r = r[:200] + "..."
    return r


def _snake(name):
    out = []
    for ch in name:
        if ch.isupper():
            out.append("_")
            out.append(ch.lower())
        else:
            out.append(ch)
    return "".join(out)


def _line_of(exc):
    tb = getattr(exc, "__traceback__", None)
    line = None
    while tb is not None:
        try:
            if tb.tb_frame.f_code.co_filename == _SCRIPT:
                line = tb.tb_lineno
        except Exception:
            pass
        tb = tb.tb_next
    return line


def describe(exc):
    """Error text for a failed test or script: message plus the script line."""
    name = type(exc).__name__
    try:
        msg = str(exc)
    except Exception:
        msg = ""
    line = _line_of(exc)
    if name == "SyntaxError":
        line = getattr(exc, "lineno", None) or line
    if isinstance(exc, AssertionError):
        if not msg and line is not None and 0 < line <= len(_lines):
            msg = "assertion failed: " + _lines[line - 1].strip()
        elif not msg:
            msg = "assertion failed"
    else:
        msg = name + (": " + msg if msg else "")
    if line is not None:
        msg = msg + " (line " + str(line) + ")"
    return _mask(msg)


def describe_uncaught(exc):
    """Error text for an exception that ended the script: `describe` plus the
    traceback through the user's code (prelude frames are left out)."""
    msg = describe(exc)
    frames = []
    tb = getattr(exc, "__traceback__", None)
    while tb is not None:
        try:
            code = tb.tb_frame.f_code
            if code.co_filename == _SCRIPT:
                n = tb.tb_lineno
                src = _lines[n - 1].strip() if 0 < n <= len(_lines) else ""
                frames.append('  File "<script>", line ' + str(n) + ", in " + code.co_name + "\n    " + src)
        except Exception:
            pass
        tb = tb.tb_next
    if not frames:
        return msg
    return msg + "\n" + _mask("Traceback (most recent call last):\n" + "\n".join(frames))


# ------------------------------------------------------------------- values
def _type_name(v):
    if v is None:
        return "null"
    if isinstance(v, bool):
        return "boolean"
    if isinstance(v, (int, float)):
        return "number"
    if isinstance(v, str):
        return "string"
    if isinstance(v, (list, tuple)):
        return "array"
    if isinstance(v, dict):
        return "object"
    if callable(v):
        return "function"
    return type(v).__name__.lower()


def _is_num(v):
    return isinstance(v, (int, float)) and not isinstance(v, bool)


def _strict_eq(a, b):
    if isinstance(a, bool) != isinstance(b, bool):
        return False
    return a == b


def _deep_eq(a, b):
    if isinstance(a, bool) != isinstance(b, bool):
        return False
    if isinstance(a, dict) and isinstance(b, dict):
        if len(a) != len(b):
            return False
        for k in a:
            if k not in b or not _deep_eq(a[k], b[k]):
                return False
        return True
    if isinstance(a, (list, tuple)) and isinstance(b, (list, tuple)):
        if len(a) != len(b):
            return False
        for i in range(len(a)):
            if not _deep_eq(a[i], b[i]):
                return False
        return True
    return a == b


def _get_path(obj, path, nested):
    parts = [path]
    if nested:
        parts = []
        cur = ""
        for ch in str(path):
            if ch in ".[]":
                if cur:
                    parts.append(cur)
                cur = ""
            else:
                cur += ch
        if cur:
            parts.append(cur)
    cur = obj
    for p in parts:
        if isinstance(cur, dict):
            if p in cur:
                cur = cur[p]
                continue
            return False, None
        if isinstance(cur, (list, tuple)):
            try:
                i = int(p)
            except Exception:
                return False, None
            if -len(cur) <= i < len(cur):
                cur = cur[i]
                continue
            return False, None
        if isinstance(p, str) and cur is not None and hasattr(cur, p):
            cur = getattr(cur, p)
            continue
        return False, None
    return True, cur


# ------------------------------------------------------------------- expect
_CHAIN = (
    "to be been is that which and has have with at of same but does still also a_ an_ "
    "it itself then"
).split()
_CHAIN_WORDS = set(["to", "be", "been", "is", "that", "which", "and", "has", "have", "with",
                    "at", "of", "same", "but", "does", "still", "also", "it", "itself", "then",
                    "not_", "to_not"])


class _Expect:
    def __init__(self, obj, msg=None, flags=None):
        self._obj = obj
        self._msg = msg
        self._f = flags or {}

    def _with(self, **kw):
        f = dict(self._f)
        f.update(kw)
        return _Expect(self._obj, self._msg, f)

    def _flag(self, name):
        return self._f.get(name, False)

    def _assert(self, ok, pos, neg):
        if self._flag("neg"):
            ok = not ok
            text = neg
        else:
            text = pos
        if not ok:
            if self._msg:
                text = self._msg + ": " + text
            raise AssertionError(text)
        return self

    def __getattr__(self, name):
        if name.startswith("_"):
            raise AttributeError(name)
        if name in _CHAIN_WORDS:
            if name in ("not_", "to_not"):
                return self._with(neg=not self._flag("neg"))
            return self
        snake = _snake(name)
        if snake != name:
            return getattr(self, snake)
        raise AttributeError("pm.expect(...) has no assertion " + repr(name))

    # chain flags
    @_pyprop
    def deep(self):
        return self._with(deep=True)

    @_pyprop
    def nested(self):
        return self._with(nested=True)

    @_pyprop
    def own(self):
        return self._with(own=True)

    @_pyprop
    def any(self):
        return self._with(any=True)

    @_pyprop
    def all(self):
        return self._with(all=True)

    @_pyprop
    def ordered(self):
        return self._with(ordered=True)

    @_pyprop
    def include(self):
        return self._with(include=True, call="include")

    includes = contain = contains = include

    @_pyprop
    def length(self):
        return self._with(lenflag=True, call="length")

    def __call__(self, *args):
        call = self._f.get("call")
        if call == "include":
            return self._include(*args)
        if call == "length":
            return self.length_of(*args)
        raise TypeError("this assertion is not callable")

    # value used by numeric comparisons (`.length.above(2)` compares len)
    def _num(self):
        if self._flag("lenflag"):
            try:
                return len(self._obj)
            except Exception:
                return None
        return self._obj

    def _cmp(self, ok_fn, word, n, negword):
        o = self._num()
        label = "length " if self._flag("lenflag") else ""
        try:
            ok = o is not None and ok_fn(o, n)
        except TypeError:
            ok = False
        return self._assert(
            ok,
            "expected %s%s to be %s %s" % (label, _fmt(o), word, _fmt(n)),
            "expected %s%s to be %s %s" % (label, _fmt(o), negword, _fmt(n)),
        )

    def equal(self, v):
        if self._flag("deep"):
            return self.eql(v)
        return self._assert(
            _strict_eq(self._obj, v),
            "expected %s to equal %s" % (_fmt(self._obj), _fmt(v)),
            "expected %s to not equal %s" % (_fmt(self._obj), _fmt(v)),
        )

    equals = eq = equal

    def eql(self, v):
        return self._assert(
            _deep_eq(self._obj, v),
            "expected %s to deeply equal %s" % (_fmt(self._obj), _fmt(v)),
            "expected %s to not deeply equal %s" % (_fmt(self._obj), _fmt(v)),
        )

    eqls = eql

    def above(self, n):
        return self._cmp(lambda a, b: a > b, "above", n, "at most")

    gt = greater_than = above

    def below(self, n):
        return self._cmp(lambda a, b: a < b, "below", n, "at least")

    lt = less_than = below

    def least(self, n):
        return self._cmp(lambda a, b: a >= b, "at least", n, "below")

    gte = greater_than_or_equal = least

    def most(self, n):
        return self._cmp(lambda a, b: a <= b, "at most", n, "above")

    lte = less_than_or_equal = most

    def within(self, lo, hi):
        o = self._num()
        ok = o is not None and lo <= o <= hi
        return self._assert(
            ok,
            "expected %s to be within %s..%s" % (_fmt(o), _fmt(lo), _fmt(hi)),
            "expected %s to not be within %s..%s" % (_fmt(o), _fmt(lo), _fmt(hi)),
        )

    def close_to(self, v, delta=0.01):
        o = self._obj
        ok = _is_num(o) and abs(o - v) <= delta
        return self._assert(
            ok,
            "expected %s to be close to %s +/- %s" % (_fmt(o), _fmt(v), _fmt(delta)),
            "expected %s to not be close to %s +/- %s" % (_fmt(o), _fmt(v), _fmt(delta)),
        )

    approximately = close_to

    def a(self, kind):
        o = self._obj
        if isinstance(kind, str):
            want = kind.lower()
            t = _type_name(o)
            ok = t == want or (want in ("dict", "object") and isinstance(o, dict)) \
                or (want in ("list", "array") and isinstance(o, (list, tuple))) \
                or (want in ("str",) and isinstance(o, str)) \
                or (want in ("int", "integer") and isinstance(o, int) and not isinstance(o, bool)) \
                or (want == "float" and isinstance(o, float)) \
                or (want == "bool" and isinstance(o, bool)) \
                or (want in ("none", "nonetype") and o is None)
            label = kind
        else:
            ok = isinstance(o, kind) and not (kind is int and isinstance(o, bool))
            label = getattr(kind, "__name__", str(kind))
        return self._assert(
            ok,
            "expected %s to be a %s but got %s" % (_fmt(o), label, _type_name(o)),
            "expected %s to not be a %s" % (_fmt(o), label),
        )

    an = a

    def _contains(self, o, v):
        deep = self._flag("deep")
        if isinstance(o, str):
            return isinstance(v, str) and v in o
        if isinstance(o, (list, tuple)):
            for x in o:
                if (_deep_eq(x, v) if deep or isinstance(v, (dict, list)) else _strict_eq(x, v)):
                    return True
            return False
        if isinstance(o, dict):
            if isinstance(v, dict):
                for k in v:
                    if k not in o or not (_deep_eq(o[k], v[k]) if deep else _strict_eq(o[k], v[k])):
                        return False
                return True
            return False
        return False

    def _include(self, v):
        o = self._obj
        if self._flag("any") or self._flag("all"):
            pass
        return self._assert(
            self._contains(o, v),
            "expected %s to include %s" % (_fmt(o), _fmt(v)),
            "expected %s to not include %s" % (_fmt(o), _fmt(v)),
        )

    def property(self, name, *value):
        o = self._obj
        nested = self._flag("nested")
        if self._flag("own") and isinstance(o, dict):
            has = name in o
            val = o[name] if has else None
        else:
            has, val = _get_path(o, name, nested)
        if value:
            want = value[0]
            eq = _deep_eq(val, want) if self._flag("deep") else _strict_eq(val, want)
            self._assert(
                has and eq,
                "expected %s to have property %s of %s" % (_fmt(o), _fmt(name), _fmt(want)),
                "expected %s to not have property %s of %s" % (_fmt(o), _fmt(name), _fmt(want)),
            )
        else:
            self._assert(
                has,
                "expected %s to have property %s" % (_fmt(o), _fmt(name)),
                "expected %s to not have property %s" % (_fmt(o), _fmt(name)),
            )
        if not self._flag("neg") and has:
            return _Expect(val, self._msg)
        return self

    def own_property(self, name):
        return self._with(own=True).property(name)

    have_own_property = own_property

    def length_of(self, n):
        try:
            ln = len(self._obj)
        except Exception:
            ln = None
        return self._assert(
            ln == n,
            "expected %s to have length %s but got %s" % (_fmt(self._obj), _fmt(n), _fmt(ln)),
            "expected %s to not have length %s" % (_fmt(self._obj), _fmt(n)),
        )

    def match(self, pattern):
        o = self._obj
        ok = isinstance(o, str) and _regex_search(pattern, o) is not None
        return self._assert(
            ok,
            "expected %s to match %s" % (_fmt(o), _fmt(getattr(pattern, "pattern", pattern))),
            "expected %s to not match %s" % (_fmt(o), _fmt(getattr(pattern, "pattern", pattern))),
        )

    matches = match

    def string(self, s):
        o = self._obj
        return self._assert(
            isinstance(o, str) and s in o,
            "expected %s to contain %s" % (_fmt(o), _fmt(s)),
            "expected %s to not contain %s" % (_fmt(o), _fmt(s)),
        )

    def keys(self, *names):
        if len(names) == 1 and isinstance(names[0], (list, tuple)):
            names = tuple(names[0])
        elif len(names) == 1 and isinstance(names[0], dict):
            names = tuple(names[0].keys())
        o = self._obj
        have = list(o.keys()) if isinstance(o, dict) else []
        if self._flag("any"):
            ok = any(k in have for k in names)
        elif self._flag("include"):
            ok = all(k in have for k in names)
        else:
            ok = len(have) == len(names) and all(k in have for k in names)
        return self._assert(
            ok,
            "expected %s to have keys %s" % (_fmt(o), _fmt(list(names))),
            "expected %s to not have keys %s" % (_fmt(o), _fmt(list(names))),
        )

    key = keys

    def one_of(self, options):
        ok = False
        for x in options:
            if _deep_eq(x, self._obj):
                ok = True
        return self._assert(
            ok,
            "expected %s to be one of %s" % (_fmt(self._obj), _fmt(list(options))),
            "expected %s to not be one of %s" % (_fmt(self._obj), _fmt(list(options))),
        )

    def members(self, want):
        o = self._obj
        if not isinstance(o, (list, tuple)):
            ok = False
        else:
            eq = _deep_eq if self._flag("deep") or True else _strict_eq
            if self._flag("ordered"):
                if self._flag("include"):
                    ok = len(want) <= len(o) and all(eq(o[i], want[i]) for i in range(len(want)))
                else:
                    ok = len(o) == len(want) and all(eq(o[i], want[i]) for i in range(len(want)))
            else:
                ok = all(any(eq(y, x) for y in o) for x in want)
                if ok and not self._flag("include"):
                    ok = len(o) == len(want) and all(any(eq(y, x) for y in want) for x in o)
        return self._assert(
            ok,
            "expected %s to have %s members %s" % (_fmt(o), "including" if self._flag("include") else "the same", _fmt(list(want))),
            "expected %s to not have the same members as %s" % (_fmt(o), _fmt(list(want))),
        )

    def satisfy(self, fn):
        return self._assert(
            bool(fn(self._obj)),
            "expected %s to satisfy the predicate" % _fmt(self._obj),
            "expected %s to not satisfy the predicate" % _fmt(self._obj),
        )

    satisfies = satisfy

    def instance_of(self, kind):
        name = getattr(kind, "__name__", str(kind))
        return self._assert(
            isinstance(self._obj, kind),
            "expected %s to be an instance of %s" % (_fmt(self._obj), name),
            "expected %s to not be an instance of %s" % (_fmt(self._obj), name),
        )

    def throw(self, kind=None, match=None):
        threw = False
        err = None
        try:
            self._obj()
        except BaseException as e:
            threw = True
            err = e
        ok = threw
        if threw and kind is not None:
            if isinstance(kind, str):
                ok = kind in str(err)
            elif isinstance(kind, type):
                ok = isinstance(err, kind)
            if ok and match is not None:
                ok = _regex_search(match, str(err)) is not None if not isinstance(match, str) or True else True
        return self._assert(
            ok,
            "expected function to throw%s" % ((" " + getattr(kind, "__name__", str(kind))) if kind is not None else ""),
            "expected function to not throw" + ((" but it threw " + _fmt(str(err))) if threw else ""),
        )

    throws = raise_error = throw

    def respond_to(self, name):
        o = self._obj
        ok = hasattr(o, name) and callable(getattr(o, name))
        return self._assert(
            ok,
            "expected %s to respond to %s" % (_fmt(o), _fmt(name)),
            "expected %s to not respond to %s" % (_fmt(o), _fmt(name)),
        )

    def increase(self, subject, prop=None):
        return self._change(subject, prop, "increase", lambda a, b: b > a)

    increases = increase

    def decrease(self, subject, prop=None):
        return self._change(subject, prop, "decrease", lambda a, b: b < a)

    decreases = decrease

    def change(self, subject, prop=None):
        return self._change(subject, prop, "change", lambda a, b: a != b)

    changes = change

    def _change(self, subject, prop, word, test):
        def read():
            if prop is None:
                return subject()
            if isinstance(subject, dict):
                return subject[prop]
            return getattr(subject, prop)

        before = read()
        self._obj()
        after = read()
        return self._assert(
            test(before, after),
            "expected the value to %s (%s -> %s)" % (word, _fmt(before), _fmt(after)),
            "expected the value to not %s (%s -> %s)" % (word, _fmt(before), _fmt(after)),
        )

    def _prop(self, ok, word, verb="be "):
        return self._assert(
            ok,
            "expected %s to %s%s" % (_fmt(self._obj), verb, word),
            "expected %s to not %s%s" % (_fmt(self._obj), verb, word),
        )

    @_pyprop
    def ok(self):
        return self._prop(bool(self._obj), "truthy")

    truthy = ok

    @_pyprop
    def falsy(self):
        return self._prop(not self._obj, "falsy")

    @_pyprop
    def true(self):
        return self._prop(self._obj is True, "True")

    @_pyprop
    def false(self):
        return self._prop(self._obj is False, "False")

    @_pyprop
    def null(self):
        return self._prop(self._obj is None, "None")

    none = null

    @_pyprop
    def exist(self):
        return self._prop(self._obj is not None, "exist", "")

    exists = exist

    @_pyprop
    def nan(self):
        o = self._obj
        return self._prop(isinstance(o, float) and o != o, "NaN")

    @_pyprop
    def finite(self):
        o = self._obj
        return self._prop(_is_num(o) and o == o and o not in (float("inf"), float("-inf")), "finite")

    @_pyprop
    def empty(self):
        o = self._obj
        try:
            ok = len(o) == 0
        except Exception:
            ok = False
        return self._prop(ok, "empty")

    @_pyprop
    def callable_(self):
        return self._prop(callable(self._obj), "callable")

    def json_schema(self, schema):
        err = _check_schema(self._obj, schema, "$")
        return self._assert(
            err is None,
            "expected %s to satisfy the JSON schema: %s" % (_fmt(self._obj), err),
            "expected %s to not satisfy the JSON schema" % _fmt(self._obj),
        )


def _check_schema(v, schema, path):
    """Small JSON Schema subset: type, required, properties, items, enum, min/max."""
    if not isinstance(schema, dict):
        return None
    t = schema.get("type")
    if t is not None:
        names = t if isinstance(t, list) else [t]
        have = _type_name(v)
        ok = False
        for n in names:
            if n == have or (n == "integer" and isinstance(v, int) and not isinstance(v, bool)) \
                    or (n == "number" and _is_num(v)):
                ok = True
        if not ok:
            return "%s should be %s but is %s" % (path, "/".join(names), have)
    if "enum" in schema and not any(_deep_eq(v, x) for x in schema["enum"]):
        return "%s should be one of %s" % (path, _fmt(schema["enum"]))
    if "const" in schema and not _deep_eq(v, schema["const"]):
        return "%s should equal %s" % (path, _fmt(schema["const"]))
    if _is_num(v):
        if "minimum" in schema and v < schema["minimum"]:
            return "%s should be >= %s" % (path, schema["minimum"])
        if "maximum" in schema and v > schema["maximum"]:
            return "%s should be <= %s" % (path, schema["maximum"])
    if isinstance(v, str):
        if "minLength" in schema and len(v) < schema["minLength"]:
            return "%s is shorter than %s" % (path, schema["minLength"])
        if "maxLength" in schema and len(v) > schema["maxLength"]:
            return "%s is longer than %s" % (path, schema["maxLength"])
    if isinstance(v, dict):
        for k in schema.get("required", []):
            if k not in v:
                return "%s is missing required property %s" % (path, _fmt(k))
        for k, sub in schema.get("properties", {}).items():
            if k in v:
                e = _check_schema(v[k], sub, path + "." + k)
                if e:
                    return e
    if isinstance(v, (list, tuple)):
        if "minItems" in schema and len(v) < schema["minItems"]:
            return "%s has fewer than %s items" % (path, schema["minItems"])
        if "maxItems" in schema and len(v) > schema["maxItems"]:
            return "%s has more than %s items" % (path, schema["maxItems"])
        if isinstance(schema.get("items"), dict):
            for i in range(len(v)):
                e = _check_schema(v[i], schema["items"], "%s[%d]" % (path, i))
                if e:
                    return e
    return None


def _expect(value, message=None):
    return _Expect(value, message)


# --------------------------------------------------------------- re (basic)
def _regex_search(pattern, text):
    """Regex search through the `re` module when the host provides one; else substring."""
    m = _modules.get("re")
    if m is not None:
        return m.search(pattern, text)
    p = getattr(pattern, "pattern", pattern)
    return True if p in text else None


# ---------------------------------------------------------------- variables
def _resolve(key):
    for scope in ("local", "data", "environment"):
        s = _vars[scope]
        if key in s:
            return s[key]
    return None


def _replace_in(text):
    text = str(text)
    out = []
    i = 0
    n = len(text)
    while i < n:
        j = text.find("{{", i)
        if j < 0:
            break
        k = text.find("}}", j + 2)
        if k < 0:
            break
        key = text[j + 2:k].strip()
        v = _resolve(key)
        out.append(text[i:j])
        out.append(text[j:k + 2] if v is None else v)
        i = k + 2
    out.append(text[i:])
    return "".join(out)


# What `pm.globals` / `pm.collection_variables` set (aliases of run values).
_aliases = {}


class _Scope:
    # `run=True` (pm.environment, pm.collection_variables, pm.globals; ADR 0030): get/has use
    # the normal lookup and set/unset/clear act on run values (`local`), mirrored into the
    # named scope so hosts still see what the script set. `globals` and `collection` are not
    # scopes any more: aliases for imported Postman scripts, with only what they set.
    def __init__(self, name, resolving=False, readonly=False, run=False):
        self._name = name
        self._resolving = resolving
        self._readonly = readonly
        self._run = run

    def _d(self):
        if self._name in ("globals", "collection"):
            return _aliases.setdefault(self._name, {})
        return _vars[self._name]

    def get(self, key, default=None):
        v = _resolve(key) if (self._resolving or self._run) else self._d().get(key)
        return default if v is None else v

    def set(self, key, value):
        if self._readonly:
            raise TypeError("this scope is read-only")
        self._d()[str(key)] = _s(value)
        if self._run:
            _vars["local"][str(key)] = _s(value)

    def unset(self, key):
        self._d().pop(key, None)
        if self._run:
            _vars["local"].pop(key, None)

    def has(self, key):
        if self._resolving or self._run:
            return _resolve(key) is not None
        return key in self._d()

    def clear(self):
        if self._run:
            for k in list(self._d().keys()):
                _vars["local"].pop(k, None)
        self._d().clear()

    def to_object(self):
        if self._resolving:
            out = {}
            for scope in ("environment", "data", "local"):
                out.update(_vars[scope])
            return out
        return dict(self._d())

    to_dict = to_object

    def replace_in(self, text):
        return _replace_in(text)

    def __getitem__(self, key):
        v = self.get(key)
        if v is None:
            raise KeyError(key)
        return v

    def __setitem__(self, key, value):
        self.set(key, value)

    def __contains__(self, key):
        return self.has(key)

    def __getattr__(self, name):
        snake = _snake(name)
        if snake != name and not name.startswith("_"):
            return getattr(self, snake)
        raise AttributeError(name)


# ------------------------------------------------------------ response/request
class _Headers:
    def __init__(self, items):
        self._items = [(h["key"], h["value"]) for h in items]

    def get(self, name, default=None):
        low = str(name).lower()
        vals = [v for (k, v) in self._items if k.lower() == low]
        if not vals:
            return default
        return ", ".join(vals)

    def has(self, name):
        low = str(name).lower()
        return any(k.lower() == low for (k, v) in self._items)

    def __contains__(self, name):
        return self.has(name)

    def __getitem__(self, name):
        v = self.get(name)
        if v is None:
            raise KeyError(name)
        return v

    def __iter__(self):
        return iter([k for (k, v) in self._items])

    def __len__(self):
        return len(self._items)

    def items(self):
        return list(self._items)

    def keys(self):
        return [k for (k, v) in self._items]

    def to_dict(self):
        out = {}
        for k, v in self._items:
            out[k.lower()] = self.get(k)
        return out

    def add(self, key, value):
        self._items.append((str(key), _s(value)))

    def remove(self, name):
        low = str(name).lower()
        self._items = [(k, v) for (k, v) in self._items if k.lower() != low]

    def upsert(self, key, value):
        self.remove(key)
        self.add(key, value)


class _ResponseTo:
    """`pm.response.to.have.status(200)` / `pm.response.to.be.ok` assertions."""

    def __init__(self, r, neg=False):
        self._r = r
        self._neg = neg

    def _check(self, ok, pos, neg):
        if self._neg:
            ok = not ok
            pos = neg
        if not ok:
            raise AssertionError(pos)
        return True

    def __getattr__(self, name):
        if name.startswith("_"):
            raise AttributeError(name)
        if name in ("to", "be", "have", "been", "is", "and"):
            return self
        if name in ("not_", "no"):
            return _ResponseTo(self._r, not self._neg)
        snake = _snake(name)
        if snake != name:
            return getattr(self, snake)
        raise AttributeError("pm.response.to has no assertion " + repr(name))

    def status(self, s):
        r = self._r
        ok = (r.code == s) if isinstance(s, int) else (r.reason == s)
        return self._check(
            ok,
            "expected response to have status %s but got %s %s" % (_fmt(s), r.code, r.reason),
            "expected response to not have status %s" % _fmt(s),
        )

    def header(self, name, value=None):
        h = self._r.headers
        ok = h.has(name) and (value is None or h.get(name) == str(value))
        return self._check(
            ok,
            "expected response to have header %s%s" % (_fmt(name), "" if value is None else " of " + _fmt(value)),
            "expected response to not have header %s" % _fmt(name),
        )

    def body(self, text=None):
        b = self._r.body
        ok = bool(b) if text is None else (text in b if not isinstance(text, str) else b == text)
        return self._check(ok, "expected response body to match", "expected response body to not match")

    def json_body(self, path=None, value=None):
        try:
            body = self._r.json()
        except Exception:
            return self._check(False, "expected response body to be valid JSON", "expected response body to not be valid JSON")
        if path is None:
            return self._check(True, "", "expected response body to not be valid JSON")
        if isinstance(path, (dict, list)):
            return self._check(
                _deep_eq(body, path),
                "expected JSON body to deeply equal %s" % _fmt(path),
                "expected JSON body to not deeply equal %s" % _fmt(path),
            )
        has, val = _get_path(body, path, True)
        ok = has and (value is None or _deep_eq(val, value))
        return self._check(
            ok,
            "expected JSON path %s%s" % (_fmt(path), "" if value is None else " to be %s but got %s" % (_fmt(value), _fmt(val))),
            "expected JSON path %s to not exist" % _fmt(path),
        )

    def json_schema(self, schema):
        body = self._r.json()
        err = _check_schema(body, schema, "$")
        return self._check(err is None, "expected response body to satisfy the JSON schema: %s" % err,
                           "expected response body to not satisfy the JSON schema")

    def match_schema(self, schema):
        return self.json_schema(schema)

    def response_time_below(self, ms):
        t = self._r.response_time
        return self._check(t < ms, "expected response time %sms to be below %sms" % (t, ms),
                           "expected response time %sms to not be below %sms" % (t, ms))

    def _code_in(self, lo, hi, word):
        c = self._r.code
        return self._check(lo <= c <= hi, "expected response to be %s but got %s" % (word, c),
                           "expected response to not be %s" % word)

    @_pyprop
    def ok(self):
        return self._check(self._r.code == 200, "expected response to be 200 OK but got %s" % self._r.code,
                           "expected response to not be 200 OK")

    @_pyprop
    def success(self):
        return self._code_in(200, 299, "successful (2xx)")

    @_pyprop
    def redirection(self):
        return self._code_in(300, 399, "a redirect (3xx)")

    @_pyprop
    def client_error(self):
        return self._code_in(400, 499, "a client error (4xx)")

    @_pyprop
    def server_error(self):
        return self._code_in(500, 599, "a server error (5xx)")

    @_pyprop
    def error(self):
        return self._code_in(400, 599, "an error (4xx/5xx)")

    @_pyprop
    def not_found(self):
        return self._code_in(404, 404, "404")

    @_pyprop
    def unauthorized(self):
        return self._code_in(401, 401, "401")

    @_pyprop
    def forbidden(self):
        return self._code_in(403, 403, "403")

    @_pyprop
    def created(self):
        return self._code_in(201, 201, "201")

    @_pyprop
    def accepted(self):
        return self._code_in(202, 202, "202")

    @_pyprop
    def bad_request(self):
        return self._code_in(400, 400, "400")

    @_pyprop
    def with_body(self):
        return self._check(bool(self._r.body), "expected response to have a body", "expected response to not have a body")

    @_pyprop
    def json(self):
        try:
            self._r.json()
            ok = True
        except Exception:
            ok = False
        return self._check(ok, "expected response body to be valid JSON", "expected response body to not be valid JSON")


class _Response:
    def __init__(self, raw):
        self._raw = raw
        self.code = raw["code"]
        self.status = raw["code"]
        self.status_code = raw["code"]
        self.reason = raw["status"]
        self.status_text = raw["status"]
        self.headers = _Headers(raw.get("headers") or [])
        self.body = raw["body"]
        self.response_time = raw.get("response_time_ms", 0)
        self.size = raw.get("size", 0)
        self.timings = raw.get("timings")
        self._parsed = None
        self._has = False
        self.to = _ResponseTo(self)

    @_pyprop
    def ok(self):
        return 200 <= self.code <= 299

    def text(self):
        return self.body

    def json(self):
        if not self._has:
            self._parsed = _loads(self.body)
            self._has = True
        return self._parsed

    def __getattr__(self, name):
        snake = _snake(name)
        if snake != name and not name.startswith("_"):
            return getattr(self, snake)
        raise AttributeError(name)


class _Request:
    def __init__(self):
        self.headers = _Headers(_req["headers"])

    @_pyprop
    def method(self):
        return _req["method"]

    @method.setter
    def method(self, m):
        _req["method"] = str(m).upper()

    @_pyprop
    def url(self):
        return _req["url"]

    @url.setter
    def url(self, u):
        _req["url"] = str(u)

    @_pyprop
    def body(self):
        return _req.get("body") or ""

    @body.setter
    def body(self, b):
        _req["body"] = _s(b)

    def json(self):
        return _loads(self.body)

    def add_header(self, key, value=None):
        if isinstance(key, dict):
            key, value = key["key"], key["value"]
        self.headers.add(key, value)

    def remove_header(self, key):
        self.headers.remove(key)

    def __call__(self, o=None, **kw):
        # `rigel.request(...)` (= `pm.request(...)`) in `rigel test` files: an
        # ad-hoc request through the code-first client, same as `pm.rigel.request`.
        return pm.rigel.request(o, **kw)

    def set_header(self, key, value):
        self.headers.upsert(key, value)

    def __getattr__(self, name):
        snake = _snake(name)
        if snake != name and not name.startswith("_"):
            return getattr(self, snake)
        raise AttributeError(name)


# -------------------------------------------------------------- host helpers
def _qs_enc(s):
    out = []
    for ch in str(s).encode("utf-8"):
        c = chr(ch)
        if c.isalnum() or c in "-_.~":
            out.append(c)
        else:
            out.append("%%%02X" % ch)
    return "".join(out)


def _norm_request(r):
    if isinstance(r, str):
        r = {"url": r}
    if not isinstance(r, dict):
        raise TypeError("pm.send_request: expected a URL string or a dict")
    url = r.get("url", "")
    if isinstance(url, dict):
        url = url.get("raw", "")
    headers = []
    h = r.get("headers", r.get("header"))
    if isinstance(h, dict):
        for k in h:
            headers.append({"key": str(k), "value": _s(h[k])})
    elif isinstance(h, (list, tuple)):
        for x in h:
            if isinstance(x, str) and ":" in x:
                k, v = x.split(":", 1)
                headers.append({"key": k.strip(), "value": v.strip()})
            elif isinstance(x, dict) and not x.get("disabled"):
                headers.append({"key": str(x["key"]), "value": _s(x["value"])})
            elif isinstance(x, (list, tuple)) and len(x) == 2:
                headers.append({"key": str(x[0]), "value": _s(x[1])})

    def has(name):
        return any(x["key"].lower() == name for x in headers)

    body = None
    if "json" in r:
        body = _dumps(r["json"])
        if not has("content-type"):
            headers.append({"key": "Content-Type", "value": "application/json"})
    elif "form" in r or "data" in r and isinstance(r["data"], dict):
        d = r.get("form", r.get("data"))
        body = "&".join(_qs_enc(k) + "=" + _qs_enc(_s(d[k])) for k in d)
        if not has("content-type"):
            headers.append({"key": "Content-Type", "value": "application/x-www-form-urlencoded"})
    else:
        b = r.get("body", r.get("data"))
        if isinstance(b, str):
            body = b
        elif isinstance(b, dict):
            mode = b.get("mode", "raw")
            if mode == "raw":
                body = _s(b.get("raw", ""))
            elif mode == "urlencoded":
                items = b.get("urlencoded", [])
                body = "&".join(_qs_enc(x["key"]) + "=" + _qs_enc(_s(x["value"])) for x in items if not x.get("disabled"))
                if not has("content-type"):
                    headers.append({"key": "Content-Type", "value": "application/x-www-form-urlencoded"})
        elif b is not None:
            body = _s(b)
    out = {"method": str(r.get("method", "GET")).upper(), "url": str(url), "headers": headers}
    if body is not None:
        out["body"] = body
    return out


def _send_request(request, callback=None):
    try:
        res = _Response(_host("send", _norm_request(request)))
    except Exception as e:
        if callback is not None:
            callback(e, None)
            return None
        raise
    if callback is not None:
        callback(None, res)
        return None
    return res


def _find_code(text, pattern=None, lo=4, hi=8):
    if pattern is not None:
        m = _regex_search(pattern, text)
        if m is None:
            return None
        try:
            return m.group(1) if m.groups() else m.group(0)
        except Exception:
            return None
    # default: a 4-8 digit run bounded by non-word characters
    n = len(text)
    i = 0
    while i < n:
        if text[i].isdigit() and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
            j = i
            while j < n and text[j].isdigit():
                j += 1
            if lo <= j - i <= hi and (j == n or not (text[j].isalnum() or text[j] == "_")):
                return text[i:j]
            i = j
        else:
            i += 1
    return None


class _Item(dict):
    """A captured message; `.code()` extracts a verification code, `.link()` a link."""

    def link(self, pattern=None):
        links = self.get("links") or []
        if pattern is None:
            return links[0] if links else None
        for l in links:
            if _regex_search(pattern, l):
                return l
        return None

    def otp(self, digits=None):
        n = 0 if digits is None else int(digits)
        return self.code(None, n or 4, n or 8)

    def code(self, pattern=None, _lo=4, _hi=8):
        for key in ("text", "body"):
            t = self.get(key)
            if isinstance(t, str):
                c = _find_code(t, pattern, _lo, _hi)
                if c is not None:
                    return c
        h = self.get("html")
        if isinstance(h, str):
            plain = []
            depth = False
            for ch in h:
                if ch == "<":
                    depth = True
                    plain.append(" ")
                elif ch == ">":
                    depth = False
                elif not depth:
                    plain.append(ch)
            return _find_code("".join(plain), pattern, _lo, _hi)
        return None


class _Capture:
    def __init__(self, channel):
        self._channel = channel

    def _call(self, op, flt, options):
        return _host("capture", {"op": op, "channel": self._channel, "filter": flt or {}, "options": options or {}})

    def wait_for(self, filter=None, **options):
        r = self._call("wait", filter, options)
        return _Item(r) if isinstance(r, dict) else r

    def list(self, filter=None):
        return [_Item(x) if isinstance(x, dict) else x for x in self._call("list", filter, None)]

    def clear(self, filter=None):
        self._call("clear", filter, None)

    def __getattr__(self, name):
        snake = _snake(name)
        if snake != name and not name.startswith("_"):
            return getattr(self, snake)
        raise AttributeError(name)


class _Mail(_Capture):
    """`pm.mail`: the mail catcher (`wait_for`, `list`, `clear`) and `send` through SMTP."""

    def send(self, spec=None, to=None, subject="", text=None, html=None, cc=None, bcc=None,
             headers=None, connection=None, attachments=None, **kw):
        """Send one e-mail; `from_` (or `"from"` in a dict) sets the sender."""
        s = dict(spec or {})
        for k, v in (("to", to), ("subject", subject), ("text", text), ("html", html), ("cc", cc),
                     ("bcc", bcc), ("headers", headers), ("connection", connection),
                     ("attachments", attachments), ("from", kw.get("from_"))):
            if v is not None and (k not in s or k == "subject" and v):
                s[k] = v
        if not any(k in s for k in ("to", "cc", "bcc")):
            raise ValueError("pm.mail.send needs `to`")
        s["op"] = "mail"
        return _host("messages", s)


class _OAuth:
    """`pm.oauth`: the fake identity provider of the project's Test services."""

    def __init__(self, set_run):
        self._set_run = set_run

    def _call(self, op, **extra):
        try:
            return _host("capture", dict({"channel": "oauth", "op": op}, **extra))
        except Exception as e:
            if "capture servers are not enabled" in str(e) or "unknown capture channel" in str(e):
                raise RuntimeError("pm.oauth is not enabled (turn on OAuth/OIDC in Test services, or run with --capture --oidc)")
            raise

    def login(self, user, preset=None, client=None, scope=None, audience=None):
        t = self._call("login", user=str(user), preset=preset, client=client, scope=scope, audience=audience)
        for key, name in (("access_token", "oauth_access_token"), ("id_token", "oauth_id_token"), ("refresh_token", "oauth_refresh_token")):
            if isinstance(t, dict) and t.get(key):
                self._set_run(name, t[key])
        return t

    def fault(self, kind, client=None, times=None, delay_ms=None, **kw):
        spec = {"kind": kind}
        if client is not None:
            spec["client"] = client
        if times is not None:
            spec["times"] = times
        if delay_ms is not None:
            spec["delayMs"] = delay_ms
        spec.update(kw)
        return self._call("fault", spec=spec)

    def clear_faults(self):
        self._call("clearFaults")

    def faults(self):
        return self._call("faults")

    def users(self):
        return self._call("users")

    def issuer(self, preset=None):
        return self._call("issuer", preset=preset)

    def __getattr__(self, name):
        snake = _snake(name)
        if snake != name and not name.startswith("_"):
            return getattr(self, snake)
        raise AttributeError(name)


class _Mock:
    def _call(self, op, spec=None):
        return _host("capture", {"op": op, "channel": "mock", "spec": spec})

    def verify(self, spec=None, **kw):
        self._call("verify", dict(spec or {}, **kw))
        return True

    def verify_in_order(self, specs):
        self._call("verifyOrder", specs)
        return True

    def calls(self, spec=None, **kw):
        return self._call("calls", dict(spec or {}, **kw))

    def clear(self):
        self._call("clear")

    def fault(self, spec=None, **kw):
        self._call("fault", spec if isinstance(spec, str) else dict(spec or {}, **kw))

    def clear_faults(self):
        self._call("clearFaults")

    def __getattr__(self, name):
        snake = _snake(name)
        if snake != name and not name.startswith("_"):
            return getattr(self, snake)
        raise AttributeError(name)


class _Dns:
    def resolve(self, name, type="A", **o):
        return _host("probe", {"op": "dns", "name": str(name), "type": type, "resolver": o.get("resolver"), "timeout_ms": o.get("timeout")})


class _Tcp:
    def check(self, host, port, **o):
        return _host("probe", {"op": "tcp", "host": str(host), "port": int(port), "timeout_ms": o.get("timeout")})


class _Tls:
    def inspect(self, host, port=443, **o):
        r = _host("probe", {"op": "tls", "host": str(host), "port": int(port), "sni": o.get("sni"), "timeout_ms": o.get("timeout")})
        r["leaf"] = r["chain"][0]
        return r


_B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"


def _b64url_decode(s):
    s = str(s).replace("-", "+").replace("_", "/").rstrip("=")
    bits = 0
    acc = 0
    out = bytearray()
    for ch in s:
        v = _B64.find(ch)
        if v < 0:
            raise ValueError("invalid base64 character " + repr(ch))
        acc = (acc << 6) | v
        bits += 6
        if bits >= 8:
            bits -= 8
            out.append((acc >> bits) & 0xFF)
            acc &= (1 << bits) - 1
    return bytes(out)


def _jwt_decode(token):
    t = str(token).strip()
    if t.lower().startswith("bearer "):
        t = t[7:].strip()
    parts = t.split(".")
    if len(parts) != 3:
        raise ValueError("not a JWT (expected three dot-separated segments)")
    try:
        header = _loads(_b64url_decode(parts[0]).decode("utf-8"))
        payload = _loads(_b64url_decode(parts[1]).decode("utf-8"))
    except Exception as e:
        raise ValueError("not a JWT: " + str(e))
    return {"header": header, "payload": payload, "signature": parts[2]}


class _Jwt:
    def decode(self, token):
        return _jwt_decode(token)

    def claims(self, token):
        return _jwt_decode(token)["payload"]

    def is_expired(self, token, skew=0):
        exp = _jwt_decode(token)["payload"].get("exp")
        return _is_num(exp) and exp <= _now_ms() // 1000 - skew

    def expires_in(self, token):
        exp = _jwt_decode(token)["payload"].get("exp")
        return (exp - _now_ms() // 1000) if _is_num(exp) else None


class _Otp:
    def _call(self, kind, secret, o, extra):
        arg = {"kind": kind, "secret": str(secret), "encoding": o.get("encoding", "base32"),
               "digits": int(o.get("digits", 6)), "algorithm": str(o.get("algorithm", "SHA1"))}
        arg.update(extra)
        return _host("otp", arg)

    def totp(self, secret, **o):
        t = o.get("timestamp")
        t = _now_ms() if t is None else int(t)
        return self._call("totp", secret, o, {"timestamp_ms": t, "period": int(o.get("period", 30))})

    def hotp(self, secret, counter, **o):
        return self._call("hotp", secret, o, {"counter": str(counter)})


class _Db:
    """`pm.db.query(conn, sql, params)`: rows come back as dicts."""

    def _call(self, arg, timeout):
        if timeout is not None:
            arg["timeout_ms"] = int(timeout)
        return _host("db", arg)

    def query(self, conn, sql, params=None, timeout=None):
        return self._call({"op": "query", "conn": str(conn), "sql": str(sql), "params": params or []}, timeout)

    def one(self, conn, sql, params=None, timeout=None):
        return self._call({"op": "one", "conn": str(conn), "sql": str(sql), "params": params or []}, timeout)

    def exec(self, conn, sql, params=None, timeout=None):
        return self._call({"op": "exec", "conn": str(conn), "sql": str(sql), "params": params or []}, timeout)

    def find(self, conn, target, filter=None, timeout=None, **opts):
        args = {"filter": filter or {}}
        args.update(opts)
        return self._call({"op": "nosql", "nosql_op": "find", "conn": str(conn), "target": str(target), "args": args}, timeout)

    def aggregate(self, conn, target, pipeline=None, timeout=None):
        return self._call({"op": "nosql", "nosql_op": "aggregate", "conn": str(conn), "target": str(target), "args": {"pipeline": pipeline or []}}, timeout)

    def get(self, conn, target, key=None, timeout=None):
        return self._call({"op": "nosql", "nosql_op": "get", "conn": str(conn), "target": str(target), "args": {"key": key}}, timeout)


class _Redis:
    """`pm.redis.get(conn, key)` and friends against a named Redis connection. Writes follow
    the connection's own rule (read-only unless it allows writes; production refuses them)."""

    def _call(self, conn, cmd, args, shape, timeout=None):
        arg = {"op": "redis", "conn": str(conn), "cmd": cmd, "args": list(args), "shape": shape}
        if timeout is not None:
            arg["timeout_ms"] = int(timeout)
        return _host("db", arg)

    def get(self, conn, key, timeout=None):
        return self._call(conn, "get", [key], "one", timeout)

    def set(self, conn, key, value, ex=None, px=None, timeout=None):
        args = [key, value]
        if ex is not None:
            args += ["EX", ex]
        if px is not None:
            args += ["PX", px]
        return self._call(conn, "set", args, "one", timeout)

    def delete(self, conn, *keys):
        return self._call(conn, "del", keys, "one")

    def exists(self, conn, key, timeout=None):
        return int(self._call(conn, "exists", [key], "one", timeout) or 0) > 0

    def ttl(self, conn, key, timeout=None):
        v = self._call(conn, "ttl", [key], "one", timeout)
        return None if v is None else int(v)

    def hgetall(self, conn, key, timeout=None):
        r = self._call(conn, "hgetall", [key], "one", timeout)
        return r if isinstance(r, dict) else {}

    def xrange(self, conn, key, start="-", end="+", count=None, timeout=None):
        args = [key, "-" if start is None else start, "+" if end is None else end]
        if count is not None:
            args += ["COUNT", count]
        rows = self._call(conn, "xrange", args, "many", timeout)
        return [{"id": e[0], "fields": e[1]} if isinstance(e, list) and len(e) == 2 else e for e in rows]

    def expect_key(self, conn, key, exists=True, equals=None, field=None, field_equals=None, ttl_between=None):
        """Raise AssertionError unless the key looks as described."""
        present = self.exists(conn, key)
        if present != bool(exists):
            raise AssertionError("pm.redis.expect_key: key `%s` %s" % (
                key, "exists but was expected to be absent" if present else "does not exist"))
        if not present:
            return None
        if field is not None:
            h = self.hgetall(conn, key)
            if field not in h:
                raise AssertionError("pm.redis.expect_key: hash `%s` has no field `%s`" % (key, field))
            if field_equals is not None and str(h[field]) != str(field_equals):
                raise AssertionError("pm.redis.expect_key: `%s`.%s is %r, expected %r" % (key, field, h[field], str(field_equals)))
        if equals is not None:
            v = self.get(conn, key)
            if str(v) != str(equals):
                raise AssertionError("pm.redis.expect_key: `%s` is %r, expected %r" % (key, v, str(equals)))
        if ttl_between is not None:
            t = self.ttl(conn, key)
            lo, hi = ttl_between
            if t is None or t < lo or t > hi:
                raise AssertionError("pm.redis.expect_key: `%s` has ttl %s s, expected between %s and %s" % (key, t, lo, hi))
        return True


class _Messages:
    """`pm.messages.wait_for(source=..., match=...)`, `expect_none(...)` and `listen(source)`."""

    def wait_for(self, source="", profile=None, match=None, timeout=None, **kw):
        return _host("messages", {"op": "wait", "source": str(source), "profile": profile, "match": match or {},
                                  "timeout_ms": timeout, "from": kw.get("from_")})

    def expect_none(self, source="", profile=None, match=None, within=5000, **kw):
        """Pass when no message matching `match` arrives within `within` ms."""
        return _host("messages", {"op": "expect_none", "source": str(source), "profile": profile, "match": match or {},
                                  "timeout_ms": within, "from": kw.get("from_")})

    def listen(self, source, profile=None):
        _host("messages", {"op": "listen", "source": str(source), "profile": profile})


def _b64encode(data):
    out = []
    for i in range(0, len(data), 3):
        chunk = data[i:i + 3]
        n = int.from_bytes(chunk, "big") << (8 * (3 - len(chunk)))
        for j in range(4):
            out.append(_B64[(n >> (18 - 6 * j)) & 63] if j <= len(chunk) else "=")
    return "".join(out)


class _Obj(dict):
    """An object read by `pm.storage.get`: a dict with `json()` and `bytes()` helpers."""

    def json(self):
        return _loads(self["text"])

    def bytes(self):
        return _b64url_decode(self.get("_base64") or "")


def _int_call(kind, arg, timeout=None):
    if timeout is not None:
        arg["timeout_ms"] = int(timeout)
    return _host(kind, arg)


class _Storage:
    """`pm.storage.get/head/exists/list/put/delete(conn, bucket, key)` for S3-compatible stores."""

    def _arg(self, op, conn, bucket, key=None, **extra):
        a = {"op": op, "conn": str(conn), "bucket": str(bucket)}
        if key is not None:
            a["key"] = str(key)
        a.update(extra)
        return a

    def get(self, conn, bucket, key, timeout=None, max_bytes=None):
        r = _int_call("storage", self._arg("get", conn, bucket, key, max_bytes=max_bytes), timeout)
        o = _Obj(r)
        o["_base64"] = o.pop("base64", "")
        return o

    def head(self, conn, bucket, key, timeout=None):
        return _int_call("storage", self._arg("head", conn, bucket, key), timeout)

    def exists(self, conn, bucket, key, timeout=None):
        return _int_call("storage", self._arg("exists", conn, bucket, key), timeout)

    def list(self, conn, bucket, prefix=None, max_keys=None, timeout=None):
        return _int_call("storage", self._arg("list", conn, bucket, prefix=prefix, max_keys=max_keys), timeout)

    def put(self, conn, bucket, key, body, content_type=None, metadata=None, timeout=None):
        is_bytes = isinstance(body, (bytes, bytearray))
        if is_bytes:
            data = _b64encode(bytes(body))
        elif isinstance(body, (dict, list)):
            data = _json_dumps(body)
            content_type = content_type or "application/json"
        else:
            data = str(body)
        return _int_call("storage", self._arg("put", conn, bucket, key, body=data, base64=is_bytes,
                                              content_type=content_type, metadata=metadata), timeout)

    def delete(self, conn, bucket, key, timeout=None):
        return _int_call("storage", self._arg("delete", conn, bucket, key), timeout)

    def wait_for(self, conn, bucket, key, until=None, timeout=5000, interval=250):
        def attempt():
            r = self.get(conn, bucket, key)
            if until is not None and not until(r):
                raise AssertionError("pm.storage.wait_for: object found but `until` is not satisfied")
            return r
        return _eventually(attempt, timeout=timeout, interval=interval)


def _log_spec(s):
    return {"query": s} if isinstance(s, str) else dict(s or {})


def _log_query(conn, spec, op="query"):
    s = _log_spec(spec)
    return _host("logs", {"op": op, "conn": str(conn), "spec": {
        "query": s.get("query"), "since": s.get("since"), "until": s.get("until"),
        "limit": s.get("limit"), "timeout_ms": s.get("timeout"), "matches": s.get("matches")}})


class _Logs:
    """`pm.logs.query / expect_line / expect_no_errors` for Loki and Elasticsearch/OpenSearch."""

    def query(self, conn, spec):
        return _log_query(conn, spec)

    def expect_line(self, conn, spec, timeout=5000, interval=250):
        s = _log_spec(spec)

        def ok(l):
            text = str(l["line"])
            if s.get("contains") is not None and str(s["contains"]) not in text:
                return False
            for k, v in (s.get("fields") or {}).items():
                if str((l.get("fields") or {}).get(k)) != str(v):
                    return False
            return True

        def attempt():
            for l in _log_query(conn, s):
                if ok(l):
                    return l
            raise AssertionError("pm.logs.expect_line: no matching log line for %s" % _json_dumps(
                {"query": s.get("query"), "contains": s.get("contains"), "matches": s.get("matches")}))
        return _eventually(attempt, timeout=timeout, interval=interval)

    def expect_no_errors(self, conn, spec):
        found = _log_query(conn, spec, "errors")
        if found:
            raise AssertionError("pm.logs.expect_no_errors: %d error log line(s); first: %s" % (len(found), str(found[0]["line"])[:300]))
        return True


def _trace_spec(s):
    o = dict(s or {})
    if o.get("trace_id") is None and o.get("traceId") is not None:
        o["trace_id"] = o["traceId"]
    if o.get("trace_id") in ("current", True):
        o["trace_id"] = _current_trace_id()
    return o


def _current_trace_id():
    for k, v in pm.request.headers.items():
        if str(k).lower() == "traceparent":
            p = str(v).split("-")
            if len(p) >= 3:
                return p[1]
    return None


def _trace_find(conn, spec):
    s = _trace_spec(spec)
    return _host("traces", {"op": "find", "conn": str(conn), "spec": {
        "service": s.get("service"), "operation": s.get("operation"),
        "tags": s.get("tags") or s.get("attributes"), "trace_id": s.get("trace_id"),
        "since": s.get("since"), "limit": s.get("limit"),
        "min_duration_ms": s.get("min_duration_ms"), "timeout_ms": s.get("timeout")}})


class _Traces:
    """`pm.traces.find / expect_span` for OpenTelemetry traces in Jaeger or Tempo."""

    def find(self, conn, spec=None):
        return _trace_find(conn, spec)

    def current_id(self):
        return _current_trace_id()

    def expect_span(self, conn, spec=None, timeout=5000, interval=250):
        s = _trace_spec(spec)
        attrs = s.get("attributes") or s.get("tags") or {}

        def ok(sp):
            if s.get("service") is not None and sp["service"] != s["service"]:
                return False
            if s.get("operation") is not None and sp["operation"] != s["operation"]:
                return False
            if s.get("error") is not None and bool(sp.get("error")) != bool(s["error"]):
                return False
            if s.get("min_duration_ms") is not None and sp["durationMs"] < s["min_duration_ms"]:
                return False
            return all(str((sp.get("tags") or {}).get(k)) == str(v) for k, v in attrs.items())

        def attempt():
            found = _trace_find(conn, s)
            for t in found:
                for sp in t["spans"]:
                    if ok(sp):
                        r = dict(sp)
                        r["traceId"] = t["traceId"]
                        return r
            raise AssertionError("pm.traces.expect_span: no matching span (%d trace(s) searched) for %s" % (len(found), _json_dumps(s)))
        return _eventually(attempt, timeout=timeout, interval=interval)


class _Browser:
    """`pm.browser`: drive a real headless browser (opt-in per collection)."""

    def _c(self, op, **kw):
        a = {"op": op}
        a.update(kw)
        return _host("browser", a)

    def open(self, url, **opts):
        return self._c("open", url=str(url), **opts)

    def click(self, selector):
        return self._c("click", selector=str(selector))

    def fill(self, selector, text):
        return self._c("fill", selector=str(selector), text=str(text))

    def text(self, selector):
        return self._c("text", selector=str(selector))

    def wait_for(self, target, timeout=None):
        if isinstance(target, dict):
            t = dict(target)
        elif str(target).startswith(("http://", "https://", "/")):
            t = {"url": str(target)}
        else:
            t = {"selector": str(target)}
        if timeout is not None:
            t["timeout_ms"] = int(timeout)
        return self._c("waitFor", **t)

    def screenshot(self, **opts):
        return self._c("screenshot", **opts)

    def cookies(self):
        return self._c("cookies")

    def local_storage(self, key=None):
        return self._c("localStorage", key=key)

    def evaluate(self, js):
        return self._c("evaluate", js=str(js))

    def url(self):
        return self._c("url")

    def close(self):
        return self._c("close")


class _Fixtures:
    def get(self, name):
        return _host("fixture", {"name": str(name)})

    def list(self):
        return _host("fixtures", {})


class _Vault:
    """`pm.vault.get("name")`: a secret from the run's secret resolver, masked in output."""

    def get(self, name):
        v = _host("vault", {"name": str(name)})
        if isinstance(v, str) and v and v not in _secrets:
            _secrets.append(v)
        return v


def _eventually(fn, timeout=5000, interval=250):
    budget = _host("remaining", {})
    timeout = min(timeout, max(0, budget - 100))
    interval = max(1, interval)
    start = _now_ms()
    attempts = 0
    last = None
    while True:
        attempts += 1
        try:
            return fn()
        except Exception as e:
            last = e
        elapsed = _now_ms() - start
        if elapsed >= timeout:
            break
        try:
            _host("sleep", {"ms": min(interval, timeout - elapsed)})
        except Exception:
            raise AssertionError("pm.eventually: cancelled after %d attempts" % attempts)
    raise AssertionError("pm.eventually: gave up after %d attempt%s in %dms (timeout %dms). Last error: %s" % (
        attempts, "" if attempts == 1 else "s", _now_ms() - start, timeout, _mask(str(last))))


# ----------------------------------------------------------------- pm.test
def _record(name, fn):
    try:
        fn()
        _tests.append({"name": str(name), "status": "passed"})
    except Exception as e:
        _tests.append({"name": str(name), "status": "failed", "error": describe(e)})


def _test(name, fn=None):
    """`pm.test("name", fn)`, or as a decorator: `@pm.test("name")` / `@pm.test`."""
    if callable(name) and fn is None:
        f = name
        _record(getattr(f, "__name__", "test"), f)
        return f
    if fn is None:
        def deco(f):
            _record(name, f)
            return f
        return deco
    _record(name, fn)
    return fn


def _skip_test(name, reason=None):
    _tests.append({"name": str(name), "status": "skipped"})


_test.skip = _skip_test


class _Console:
    def _log(self, level, args):
        _console.append({"level": level, "message": _mask(" ".join(_s(a) if not isinstance(a, str) else a for a in args))})

    def log(self, *a):
        self._log("log", a)

    def info(self, *a):
        self._log("info", a)

    def warn(self, *a):
        self._log("warn", a)

    def error(self, *a):
        self._log("error", a)

    def debug(self, *a):
        self._log("debug", a)


_console_obj = _Console()


def _print(*args, sep=" ", end="\n", file=None, flush=False):
    _console.append({"level": "log", "message": _mask(sep.join(_s(a) if not isinstance(a, str) else a for a in args))})


class _Execution:
    def skip_request(self):
        _flags["skip"] = True

    def set_next_request(self, name):
        _flags["has_next"] = True
        _flags["next"] = None if name is None else str(name)

    def __getattr__(self, name):
        snake = _snake(name)
        if snake != name and not name.startswith("_"):
            return getattr(self, snake)
        raise AttributeError(name)


class _Visualizer:
    def set(self, template, data=None):
        _flags["viz"] = {"template": _s(template), "data": data}


_published = {}
_KEY_CHARS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_.-"


class _Evidence:
    # ADR 0045: a JSON value for this step's evidence record (the engine re-checks both).
    def publish(self, key, value):
        k = str(key)
        if not (0 < len(k) <= 64) or k[0] in ".-" or any(c not in _KEY_CHARS for c in k):
            raise ValueError("rigel.evidence.publish: invalid key " + repr(k) + " (1-64 characters of A-Z a-z 0-9 _ . -)")
        try:
            text = _dumps(value)
        except Exception:
            raise TypeError("rigel.evidence.publish: the value is not JSON")
        size = len(k) + len(text)
        for other in _published:
            if other != k:
                size += len(other) + len(_dumps(_published[other]))
        if size > 256 * 1024:
            raise ValueError("rigel.evidence.publish: more than 256 KiB published for this step")
        _published[k] = _loads(text)


class _Run:
    id = _info.get("run_id", "")
    seed = _info.get("seed")

    def email(self, label="user"):
        return "run-" + (_info.get("run_id") or "local") + "+" + str(label) + "@test.local"

    def name(self, label):
        return str(label) + "-" + (_info.get("run_id") or "local")


class _Info:
    event_name = "prerequest" if _input["phase"] == "pre_request" else "test"
    request_name = _info["request_name"]
    request_id = _info["request_path"]
    iteration = _info["iteration"]
    iteration_count = _info["iteration_count"]

    def __getattr__(self, name):
        snake = _snake(name)
        if snake != name and not name.startswith("_"):
            return getattr(self, snake)
        raise AttributeError(name)


class _Rigel:
    """Code-first client (`rigel test` files only): `rigel.send("requests/x")`."""

    def _api(self, op, arg):
        a = {"op": op}
        a.update(arg)
        return _host("rigel", a)

    def _wrap(self, raw):
        r = type("RigelResponse", (), {})()
        r.status = raw["status"]
        r.status_text = raw.get("status_text", "")
        r.ok = 200 <= raw["status"] < 300
        r.headers = _Headers(raw.get("headers") or [])
        r.body = raw["body"]
        r.text = raw["body"]
        r.time = raw.get("time_ms")
        r.size = raw.get("size")
        r.url = raw.get("final_url")
        r.tests = raw.get("tests") or []
        r.header = r.headers.get

        def js():
            return _loads(raw["body"])

        r.json = js
        return r

    def _prep(self, o):
        o = dict(o)
        if "json" in o:
            o["json"] = _dumps(o["json"])
        elif isinstance(o.get("body"), (dict, list)):
            o["json"] = _dumps(o.pop("body"))
        return o

    def send(self, path, **o):
        o = self._prep(o)
        o["path"] = str(path)
        return self._wrap(self._api("send", o))

    def request(self, o=None, **kw):
        if isinstance(o, str):
            o = {"url": o}
        d = {"method": "GET"}
        d.update(o or {})
        d.update(kw)
        return self._wrap(self._api("request", self._prep(d)))

    def set_var(self, key, value):
        self._api("set_var", {"key": str(key), "value": "" if value is None else str(value)})

    def get_var(self, key):
        return self._api("get_var", {"key": str(key)})


# ------------------------------------------------------------------ pm.faker
# Same algorithm, word lists and seeding as JS `pm.faker` (extras.js makeFaker),
# so a seeded run produces the same values in both languages.
_M32 = 0xFFFFFFFF


def _imul(a, b):
    return (a * b) & _M32


def _hash_seed(text):
    h = (1779033703 ^ len(text)) & _M32
    for ch in text:
        h = _imul(h ^ ord(ch), 3432918353)
        h = ((h << 13) & _M32) | (h >> 19)
    h = _imul(h ^ (h >> 16), 2246822507)
    h = _imul(h ^ (h >> 13), 3266489909)
    return (h ^ (h >> 16)) & _M32


_FK_FIRST = ["Ava", "Liam", "Noah", "Emma", "Olivia", "Mason", "Sophia", "Lucas", "Mia", "Ethan", "Amelia", "Aarav", "Priya", "Chen", "Yuki", "Omar", "Sofia", "Mateo", "Zara", "Ivan"]
_FK_LAST = ["Smith", "Johnson", "Brown", "Garcia", "Miller", "Davis", "Patel", "Kim", "Nguyen", "Rossi", "Tanaka", "Silva", "Khan", "Novak", "Larsen", "Ortiz", "Cohen", "Murphy", "Weber", "Ito"]
_FK_WORDS = ["alpha", "bravo", "cedar", "delta", "ember", "falcon", "garnet", "harbor", "indigo", "juniper", "kepler", "lumen", "meadow", "nimbus", "onyx", "prairie", "quartz", "rapids", "summit", "tundra"]
_FK_CITIES = ["Springfield", "Riverton", "Fairview", "Georgetown", "Madison", "Clinton", "Salem", "Ashland"]
_FK_CO_A = ["Acme", "Globex", "Initech", "Umbrella", "Hooli", "Stark", "Wayne", "Vandelay"]
_FK_CO_B = ["Systems", "Labs", "Industries", "Group", "Holdings", "Works", "Partners"]
_FK_ALNUM = "abcdefghijklmnopqrstuvwxyz0123456789"


def _civil_from_days(z):
    z += 719468
    era = z // 146097
    doe = z - era * 146097
    yoe = (doe - doe // 1460 + doe // 36524 - doe // 146096) // 365
    y = yoe + era * 400
    doy = doe - (365 * yoe + yoe // 4 - yoe // 100)
    mp = (5 * doy + 2) // 153
    d = doy - (153 * mp + 2) // 5 + 1
    m = mp + 3 if mp < 10 else mp - 9
    return (y + 1 if m <= 2 else y), m, d


class _Faker:
    def __init__(self):
        seed = _info.get("seed")
        text = ("r" + str(_now_ms()) + str(id(self))) if seed is None else str(seed)
        self._a = _hash_seed(text + ":" + str(_info.get("stream") or 0))

    def _next(self):
        self._a = (self._a + 0x6D2B79F5) & _M32
        a = self._a
        t = _imul(a ^ (a >> 15), 1 | a)
        t = ((t + _imul(t ^ (t >> 7), 61 | t)) & _M32) ^ t
        return ((t ^ (t >> 14)) & _M32) / 4294967296

    def int(self, lo, hi):
        lo = -int(-lo // 1)
        hi = int(hi // 1)
        if not lo <= hi:
            raise Exception("pm.faker.int: min is greater than max")
        return lo + int(self._next() * (hi - lo + 1))

    def float(self, lo=0, hi=1):
        return lo + self._next() * (hi - lo)

    def bool(self):
        return self._next() < 0.5

    def choice(self, items):
        if not isinstance(items, (list, tuple)) or len(items) == 0:
            raise Exception("pm.faker.choice: expected a non-empty array")
        return items[self.int(0, len(items) - 1)]

    def _hex(self, n):
        return "".join("0123456789abcdef"[self.int(0, 15)] for _ in range(n))

    def digits(self, n):
        return "".join(str(self.int(0, 9)) for _ in range(n))

    def string(self, n=8):
        return "".join(_FK_ALNUM[self.int(0, len(_FK_ALNUM) - 1)] for _ in range(n))

    def uuid(self):
        a = self._hex(8)
        b = self._hex(4)
        c = "4" + self._hex(3)
        d = "89ab"[self.int(0, 3)] + self._hex(3)
        return a + "-" + b + "-" + c + "-" + d + "-" + self._hex(12)

    def first_name(self):
        return self.choice(_FK_FIRST)

    def last_name(self):
        return self.choice(_FK_LAST)

    def name(self):
        f = self.choice(_FK_FIRST)
        return f + " " + self.choice(_FK_LAST)

    def username(self):
        f = self.choice(_FK_FIRST)
        l = self.choice(_FK_LAST)
        return (f + "." + l).lower() + str(self.int(0, 99))

    def email(self, domain=None):
        f = self.choice(_FK_FIRST)
        l = self.choice(_FK_LAST)
        return (f + "." + l).lower() + str(self.int(0, 99)) + "@" + (domain or "example.com")

    def phone(self):
        a = self.int(200, 999)
        b = self.int(200, 999)
        return "+1-" + str(a) + "-" + str(b) + "-" + self.digits(4)

    def company(self):
        a = self.choice(_FK_CO_A)
        return a + " " + self.choice(_FK_CO_B)

    def city(self):
        return self.choice(_FK_CITIES)

    def address(self):
        n = self.int(1, 9999)
        w = self.choice(_FK_WORDS)
        return str(n) + " " + w + " St, " + self.choice(_FK_CITIES)

    def word(self):
        return self.choice(_FK_WORDS)

    def words(self, n=3):
        return " ".join(self.word() for _ in range(n))

    def sentence(self):
        n = self.int(4, 9)
        t = " ".join(self.word() for _ in range(n))
        return t[0].upper() + t[1:] + "."

    def ip(self):
        a = self.int(1, 254)
        b = self.int(0, 255)
        c = self.int(0, 255)
        return str(a) + "." + str(b) + "." + str(c) + "." + str(self.int(1, 254))

    def date(self):
        y, m, d = _civil_from_days(10957 + self.int(0, 30 * 365))
        return "%04d-%02d-%02d" % (y, m, d)

    def __getattr__(self, name):
        snake = _snake(name)
        if snake != name and not name.startswith("_"):
            return getattr(self, snake)
        raise AttributeError("pm.faker has no function " + repr(name))


class _PM:
    def __init__(self):
        self.environment = _Scope("environment", run=True)
        self.environment.name = _info.get("environment_name") or ""
        self.globals = _Scope("globals", run=True)
        self.collection_variables = _Scope("collection", run=True)
        self.variables = _Scope("local", resolving=True)
        self.iteration_data = _Scope("data", readonly=True)
        self.request = _Request()
        self.response = _Response(_input["response"]) if _input.get("response") else None
        self.info = _Info()
        self.run = _Run()
        self.execution = _Execution()
        self.visualizer = _Visualizer()
        self.evidence = _Evidence()
        self.mail = _Mail("mail")
        self.webhook = _Capture("webhook")
        self.sms = _Capture("sms")
        self.mock = _Mock()
        self.oauth = _OAuth(lambda k, v: self.globals.set(k, v))
        self.dns = _Dns()
        self.tcp = _Tcp()
        self.tls = _Tls()
        self.jwt = _Jwt()
        self.otp = _Otp()
        self._faker = None
        self.db = _Db()
        self.redis = _Redis()
        self.messages = _Messages()
        self.storage = _Storage()
        self.logs = _Logs()
        self.traces = _Traces()
        self.browser = _Browser()
        self.fixtures = _Fixtures()
        self.vault = _Vault()
        self.test = _test
        self.expect = _expect
        self.eventually = _eventually
        self.send_request = _send_request
        # Rigel extensions (no Postman `pm.*` uses these names): `pm.rigel` is
        # the code-first client, and its `send`/`set_var`/`get_var` are also
        # reachable here, so `rigel.send(...)` works on the top-level `rigel`.
        self.rigel = _Rigel()
        self.send = self.rigel.send
        self.set_var = self.rigel.set_var
        self.get_var = self.rigel.get_var

    @property
    def faker(self):
        if self._faker is None:
            self._faker = _Faker()
        return self._faker

    def __getattr__(self, name):
        snake = _snake(name)
        if snake != name and not name.startswith("_"):
            return getattr(self, snake)
        raise AttributeError("pm has no attribute " + repr(name))


pm = _PM()
# Rigel's own name for the scripting API; `pm` is the same object, kept for
# Postman compatibility (`rigel is pm`).
rigel = pm


# ------------------------------------------------------------ importable API
class _Module:
    def __init__(self, **attrs):
        for k in attrs:
            setattr(self, k, attrs[k])


def _json_dumps(obj, indent=None, **kw):
    return _dumps(obj, indent is not None)


_modules["json"] = _Module(loads=lambda s, **kw: _loads(s), dumps=_json_dumps)


# -------------------------------------------------------- code-first (pytest-like)
_fixtures = {}


def _fixture(fn=None, **opts):
    def reg(f):
        _fixtures[f.__name__] = f
        return f
    return reg(fn) if fn is not None else reg


def _parametrize(names, rows):
    def deco(f):
        f.__rigel_params__ = (names, rows)
        return f
    return deco


def _skip_deco(reason=None):
    def mark(f):
        f.__rigel_skip__ = True
        return f
    if callable(reason):
        return mark(reason)
    return mark


def _only(f):
    f.__rigel_only__ = True
    return f


def _params_of(fn):
    code = getattr(fn, "__code__", None)
    if code is None:
        return []
    return list(code.co_varnames[:code.co_argcount])


class _Ctx:
    def __init__(self):
        self.cache = {}
        self.teardowns = []


def _resolve_fixture(name, ctx):
    if name in ctx.cache:
        return ctx.cache[name]
    if name in ("pm", "rigel"):
        v = pm
    elif name == "expect":
        v = _expect
    elif name in _fixtures:
        f = _fixtures[name]
        args = [_resolve_fixture(p, ctx) for p in _params_of(f)]
        out = f(*args)
        if hasattr(out, "__next__"):
            v = next(out)
            ctx.teardowns.append(out)
        else:
            v = out
    else:
        raise LookupError("fixture " + repr(name) + " not found")
    ctx.cache[name] = v
    return v


def _finish_ctx(ctx):
    err = None
    for g in reversed(ctx.teardowns):
        try:
            next(g)
        except StopIteration:
            pass
        except Exception as e:
            if err is None:
                err = e
    if err is not None:
        raise err


def _fmt_param(v):
    return _s(v) if not isinstance(v, str) else v


def _codefirst(ns, opts):
    grep = opts.get("grep")
    file = opts.get("file") or "file"
    items = []
    # Rigel's own helpers are in scope as globals and through `from rigel import test`:
    # `test` itself is not a test.
    helpers = (_test, _expect, _fixture, _parametrize, _skip_deco, _only)
    for name in list(ns.keys()):
        obj = ns[name]
        if any(obj is h for h in helpers):
            continue
        if name.startswith("test") and callable(obj) and hasattr(obj, "__code__"):
            items.append((name, obj, None))
        elif name.startswith("Test") and isinstance(obj, type):
            for m in dir(obj):
                if m.startswith("test"):
                    items.append((name + " > " + m, m, obj))
    setup_module = ns.get("setup_module")
    teardown_module = ns.get("teardown_module")
    any_only = any(getattr(o, "__rigel_only__", False) for (_, o, c) in items if c is None)
    if setup_module:
        try:
            setup_module()
        except Exception as e:
            _tests.append({"name": "setup_module", "status": "failed", "error": describe(e)})
            return
    for (name, obj, cls) in items:
        fn = obj
        inst = None
        if cls is not None:
            inst = cls()
            fn = getattr(inst, obj)
        if any_only and not getattr(fn, "__rigel_only__", False):
            continue
        variants = [(name, {})]
        params = getattr(fn, "__rigel_params__", None) or getattr(getattr(fn, "__func__", None), "__rigel_params__", None)
        if params:
            names = [n.strip() for n in params[0].split(",")] if isinstance(params[0], str) else list(params[0])
            variants = []
            for row in params[1]:
                row = list(row) if isinstance(row, (list, tuple)) and len(names) > 1 else [row]
                variants.append((name + "[" + "-".join(_fmt_param(x) for x in row) + "]", dict(zip(names, row))))
        for (full, extra) in variants:
            if grep and grep.lower() not in full.lower():
                continue
            if getattr(fn, "__rigel_skip__", False):
                _tests.append({"name": full, "status": "skipped"})
                continue
            ctx = _Ctx()
            ctx.cache.update(extra)
            err = None
            try:
                if "setup_function" in ns:
                    ns["setup_function"]()
                args = [_resolve_fixture(p, ctx) for p in _params_of(fn) if p != "self"]
                fn(*args)
            except Exception as e:
                err = e
            try:
                if "teardown_function" in ns:
                    ns["teardown_function"]()
                _finish_ctx(ctx)
            except Exception as e:
                if err is None:
                    err = e
            if err is None:
                _tests.append({"name": full, "status": "passed"})
            else:
                _tests.append({"name": full, "status": "failed", "error": describe(err)})
    if teardown_module:
        try:
            teardown_module()
        except Exception as e:
            _tests.append({"name": "teardown_module", "status": "failed", "error": describe(e)})


# ------------------------------------------------------------------- finish
def finish(error):
    scopes = {}
    for k in ("environment", "data", "local"):
        d = {}
        for key in _vars[k]:
            d[key] = _s(_vars[k][key])
        scopes[k] = d
    headers = [{"key": k, "value": v} for (k, v) in pm.request.headers.items()]
    request = {"method": _s(_req["method"]), "url": _s(_req["url"]), "headers": headers}
    if _req.get("body") is not None:
        request["body"] = _s(_req["body"])
    out = {
        "variables": scopes,
        "request": request,
        "tests": [{"name": t["name"], "status": t["status"], "error": t.get("error")} for t in _tests],
        "console": _console,
        "skip_request": _flags["skip"],
        "error": None if error is None else _mask(error),
    }
    if _flags["has_next"]:
        out["next_request"] = {"name": _flags["next"]}
    if _flags["viz"] is not None:
        out["visualizer"] = _flags["viz"]
    if _published:
        out["published"] = _published
    return _dumps(out)


_user = {
    "pm": pm,
    "expect": _expect,
    "console": _console_obj,
    "print": _print,
    "test": _test,
    "fixture": _fixture,
    "parametrize": _parametrize,
    "skip": _skip_deco,
    "only": _only,
    "rigel": pm,
    "__rigel_codefirst__": _codefirst,
    "__name__": "__main__",
}


class _RigelModule(_Module):
    """`import rigel`: the code-first helpers, and every other name from `pm`
    (`rigel.environment`, `rigel.db`, ...), so `import rigel` reads like the global."""

    def __getattr__(self, name):
        return getattr(pm, name)


_modules["rigel"] = _RigelModule(
    pm=pm, expect=_expect, test=_test, fixture=_fixture, parametrize=_parametrize,
    skip=_skip_deco, only=_only, rigel=pm, send=pm.send, request=pm.request,
)

# ------------------------------------------- standard modules (ADR 0046)
# Pure-computation modules (`_std_names`, from the host) are imported here, while the import
# machinery is still open, then handed out as fixed objects by `_guard_import`. Before that,
# every loaded module's globals are audited: the real `sys`, `time` and any module outside
# `_std_internal` (also from the host) are replaced, so nothing a script reaches through an
# allowed module leads to a loader, a native OS module or the real `sys`.
_ModuleType = type(sys)


class _Closed:
    """Stands in for a module the import machinery held or a standard module held
    (`sys`, `_imp`, `_thread`, ...)."""

    def __getattr__(self, name):
        raise ImportError("module loading is not allowed in Rigel's Python sandbox")




class _NoRandom:
    """`random` for the modules that import it (`statistics`); scripts use `rigel.faker`."""

    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        raise NotImplementedError(
            "random numbers are not available in Rigel scripts; use rigel.faker (seeded per run)"
        )


class _CatchWarnings:
    """`warnings.catch_warnings`: warnings are dropped, so there is nothing to catch."""

    def __init__(self, *a, **k):
        pass

    def __enter__(self):
        return []

    def __exit__(self, *a):
        return False


def _no_warning(*a, **k):
    return None


# Warnings are dropped: scripts have no stderr, and showing one would read source files.
_std_warnings = _Module(
    warn=_no_warning, warn_explicit=_no_warning, simplefilter=_no_warning,
    filterwarnings=_no_warning, resetwarnings=_no_warning, _deprecated=_no_warning,
    catch_warnings=_CatchWarnings, filters=[],
)
# What the standard modules read from `sys`; values only, no functions of the real module.
_std_sys_values = dict(
    maxsize=sys.maxsize, maxunicode=sys.maxunicode, byteorder=sys.byteorder,
    float_info=sys.float_info, hash_info=sys.hash_info, version_info=sys.version_info,
    intern=lambda s: s, get_int_max_str_digits=lambda: 4300, getrecursionlimit=lambda: 200,
)
# `_datetime` imports `time` for `strftime`, `localtime` and `today()`: clock reads and
# formatting only (no `sleep`), wrapped by the host (`_std_time` is a dict of them).
_std_time = _Module(**_std_time)
_modules["time"] = _std_time
_modules["random"] = _NoRandom()
_modules["warnings"] = _std_warnings
_std_sys = _Module(unraisablehook=lambda args: None, modules=_modules, version="3 (rigel sandbox)", **_std_sys_values)


def _word_in(word, text):
    """True when `word` occurs in `text` as a whole identifier."""
    i = text.find(word)
    n = len(word)
    while i >= 0:
        before = text[i - 1] if i > 0 else " "
        after = text[i + n] if i + n < len(text) else " "
        if not (before.isalnum() or before == "_" or after.isalnum() or after == "_"):
            return True
        i = text.find(word, i + 1)
    return False


# Loading costs time on every run, so only the modules the script names are loaded (all of
# them when it imports `lib` modules, whose source is read later). A name in a string or a
# comment only loads a module that is not used.
_std_load = _std_names if _word_in("lib", _source) else tuple(
    n for n in _std_names if _word_in(n.partition(".")[0], _source)
)
_STD = {"time": _std_time}
# A module that failed to load (a RustPython gap) is reported by name instead of crashing
# every script.
_std_failed = {}
for _n in _std_load:
    if _n in _STD:
        continue
    try:
        __import__(_n)
        _STD[_n] = _modules[_n]
    except Exception as _e:
        _std_failed[_n] = type(_e).__name__ + ": " + str(_e)
# Allowed modules loaded along the way (`functools` by `re`, ...) are handed out too.
for _n in _std_names:
    if _n not in _STD and type(_modules.get(_n)) is _ModuleType:
        _STD[_n] = _modules[_n]
if "io" in _STD:
    _STD["io"] = _Module(StringIO=_STD["io"].StringIO, BytesIO=_STD["io"].BytesIO)
if "urllib.parse" in _STD:
    _STD["urllib"] = _Module(parse=_STD["urllib.parse"])
elif "urllib" in _STD:
    del _STD["urllib"]
_std_keep = frozenset(_std_internal)
# By identity: a module's `__name__` may differ from its key (`_collections_abc`).
_std_kept = [m for (k, m) in _modules.items() if k in _std_keep and type(m) is _ModuleType]
_std_ids = {id(m) for m in _std_kept}
for _mod in _std_kept:
    _g = _mod.__dict__
    for _k in list(_g.keys()):
        _v = _g[_k]
        if type(_v) is _ModuleType and id(_v) not in _std_ids:
            _g[_k] = _std_sys if _v is sys else _Closed()
    _g["__loader__"] = None
    _g["__spec__"] = None

# Nothing in the sandbox reads files or the terminal. RustPython registers its
# native modules (posix, _io, ...) unconditionally, so close every door a script
# could use to reach them: scrub the standard streams (a stream's class leads to
# FileIO), drop every loaded module but ours, hide the real `sys` behind a stub,
# and make `__import__` a lookup in what is left.
import builtins as _builtins

_ALLOWED = ("json", "rigel", "sys", "builtins")


class _NullStream:
    def write(self, s):
        return len(s)

    def flush(self):
        pass

    def read(self, *a):
        return ""

    def readline(self, *a):
        return ""

    def isatty(self):
        return False


for _n in ("stdin", "stdout", "stderr", "__stdin__", "__stdout__", "__stderr__"):
    try:
        setattr(sys, _n, _NullStream())
    except Exception:
        pass
# The import machinery, kept before the scrub so it can be closed below.
_boot = [m for m in (_modules.get(n) for n in ("_frozen_importlib", "_frozen_importlib_external")) if m is not None]
# Kept: ours, the audited standard modules (natives such as `_sre` look some of them up in
# `sys.modules`) and the stand-ins above.
for _n in list(_modules.keys()):
    if _n in _ALLOWED or _n in ("time", "random", "warnings"):
        continue
    if id(_modules[_n]) in _std_ids:
        continue
    try:
        del _modules[_n]
    except Exception:
        pass


_lib_cache = {}
_lib_root = _Module()


def _lib_load(name):
    """Load `scripts/lib/x.py` for `import lib.x`; cached per run."""
    if name in _lib_cache:
        return _lib_cache[name]
    path = name.replace(".", "/") + ".py"
    src = _host("library", {"path": path})
    ns = dict(_user)
    ns["__name__"] = name
    mod = _Module()
    _lib_cache[name] = mod
    try:
        exec(compile(src, path, "exec"), ns)
    except BaseException:
        del _lib_cache[name]
        raise
    mod.__dict__.update(ns)
    return mod


def _lib_import(name, fromlist):
    parts = name.split(".")
    if len(parts) == 1:
        for f in fromlist or ():
            setattr(_lib_root, f, _lib_load("lib." + f))
        return _lib_root
    leaf = _lib_load(name)
    if fromlist:
        return leaf
    cur = _lib_root
    for p in parts[1:-1]:
        nxt = getattr(cur, p, None)
        if nxt is None:
            nxt = _Module()
            setattr(cur, p, nxt)
        cur = nxt
    setattr(cur, parts[-1], leaf)
    return _lib_root


_IMPORT_HINTS = {
    "random": "use rigel.faker (seeded per run) for random test data",
    "secrets": "use rigel.faker (seeded per run) for random test data",
    "_strptime": "datetime.strptime is not available in Rigel scripts; use datetime.fromisoformat or re",
    "requests": "use rigel.send(...) / pm.sendRequest(...) for HTTP",
    "urllib.request": "use rigel.send(...) / pm.sendRequest(...) for HTTP",
}
_FILE_MODULES = ("os", "io", "pathlib", "shutil", "glob", "tempfile", "fileinput")


def _import_refusal(name):
    if name in _std_failed:
        return "module " + repr(name) + " could not be loaded in this build: " + _std_failed[name]
    if name in _std_names:
        return (
            "module " + repr(name) + " is allowed but was not loaded, because the script does "
            "not name it: write `import " + name + "` in the script"
        )
    top = name.partition(".")[0]
    allowed = ", ".join(_ALLOWED + tuple(n for n in _std_names if n not in _std_failed))
    msg = "import of " + repr(name) + " is not allowed in Rigel's Python sandbox. "
    hint = _IMPORT_HINTS.get(name) or _IMPORT_HINTS.get(top)
    if hint is None and top in _FILE_MODULES:
        hint = "file and OS access is not available to scripts (io offers only StringIO and BytesIO)"
    if hint is not None:
        msg += hint[0].upper() + hint[1:] + ". "
    return msg + "Allowed modules: " + allowed + ", and your own scripts/lib/*.py as lib.<name>."


def _guard_import(name, globals=None, locals=None, fromlist=(), level=0):
    if level == 0:
        if name in _ALLOWED:
            return _modules[name]
        m = _STD.get(name)
        if m is not None:
            # `import urllib.parse` binds the package; `from urllib.parse import x` the module.
            return m if fromlist or "." not in name else _STD[name.partition(".")[0]]
        if name == "lib" or name.startswith("lib."):
            return _lib_import(name, fromlist)
    raise ImportError(_import_refusal(name), name=name)


_builtins.__import__ = _guard_import
for _n in ("open", "input", "breakpoint", "exit", "quit", "help", "copyright", "credits", "license"):
    if hasattr(_builtins, _n):
        try:
            delattr(_builtins, _n)
        except Exception:
            pass
_builtins.print = _print

# Close the import machinery (RIGEL-AUDIT-051): the importer classes stay reachable
# through `object.__subclasses__()`, and their methods and module globals could load a
# native or frozen module (`_thread`, `time`, `_io`, ...) behind `_guard_import`'s back.
def _no_loading(*a, **k):
    raise ImportError("module loading is not allowed in Rigel's Python sandbox")


_LOADER_METHODS = (
    "find_spec", "find_module", "load_module", "create_module", "exec_module",
    "get_code", "get_source", "is_package", "module_repr", "find_distributions",
    "invalidate_caches",
)
for _f in list(getattr(sys, "meta_path", ())) + list(getattr(sys, "path_hooks", ())):
    _c = _f if isinstance(_f, type) else type(_f)
    for _m in _LOADER_METHODS:
        if hasattr(_c, _m):
            try:
                setattr(_c, _m, staticmethod(_no_loading))
            except Exception:
                pass
for _mod in _boot:
    _g = _mod.__dict__
    for _k in list(_g.keys()):
        _v = _g[_k]
        if _k.startswith("__") and _k.endswith("__") and _k not in ("__import__",):
            continue
        if type(_v) is type(sys):
            _g[_k] = _Closed()
        elif callable(_v) and not isinstance(_v, type):
            _g[_k] = _no_loading
        elif isinstance(_v, type):
            for _m in _LOADER_METHODS:
                if _m in _v.__dict__:
                    try:
                        setattr(_v, _m, staticmethod(_no_loading))
                    except Exception:
                        pass
for _n in ("meta_path", "path_hooks"):
    try:
        getattr(sys, _n)[:] = []
    except Exception:
        pass
try:
    sys.path_importer_cache.clear()
except Exception:
    pass
for _n in ("_boot", "_f", "_c", "_m", "_mod", "_g", "_k", "_v", "_e", "_std_kept", "_std_ids", "_std_load", "_n"):
    globals().pop(_n, None)

# The interpreter itself still calls `sys.unraisablehook` through this module.
_modules["sys"] = _std_sys
del sys

_exports = {
    "user_globals": _user,
    "finish": finish,
    "describe": describe,
    "describe_uncaught": describe_uncaught,
}
