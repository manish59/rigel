//! Chai BDD compatibility: forms Postman users rely on must pass (and the
//! negated forms must fail) with `pm.expect`.

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput, ScriptRequest, TestStatus,
    VariableScopes,
};

fn run(code: &str) -> Vec<(String, TestStatus, Option<String>)> {
    let input = ScriptInput {
        phase: Phase::Test,
        variables: VariableScopes::default(),
        request: ScriptRequest::default(),
        response: None,
        info: ScriptInfo::default(),
    };
    let out = QuickJsEngine
        .run(code, &input, &Limits::default())
        .unwrap();
    assert_eq!(out.error, None);
    out.tests
        .into_iter()
        .map(|t| (t.name, t.status, t.error))
        .collect()
}

/// Every snippet must pass.
const PASSING: &[&str] = &[
    // equality
    "expect(1).to.equal(1)",
    "expect({a:1}).to.deep.equal({a:1})",
    "expect({a:1}).to.eql({a:1})",
    "expect({a:{b:[1,2]}}).to.not.deep.equal({a:{b:[1,3]}})",
    "expect([1,2]).to.deep.equal([1,2])",
    "expect(NaN).to.be.NaN",
    "expect(1).to.not.equal(2)",
    "expect('a').to.not.be.equal('b')",
    // include / contain
    "expect([1,2,3]).to.include(2)",
    "expect([1,2,3]).to.contain(3)",
    "expect('foobar').to.include('oba')",
    "expect({a:1,b:2}).to.include({a:1})",
    "expect([{a:1},{b:2}]).to.deep.include({a:1})",
    "expect({x:{a:1}}).to.deep.include({x:{a:1}})",
    "expect([1,2,3]).to.not.include(5)",
    "expect([1,2,3]).to.include.members([1,2])",
    "expect([1,2,3]).to.have.members([3,2,1])",
    "expect([1,2,3]).to.have.ordered.members([1,2,3])",
    "expect([1,2,3]).to.include.ordered.members([1,2])",
    "expect([{a:1}]).to.have.deep.members([{a:1}])",
    "expect([1,2,3]).to.not.have.members([1,2])",
    "expect(new Set([1,2])).to.include(1)",
    "expect(new Map([['a',1]])).to.include(1)",
    // property
    "expect({a:1}).to.have.property('a')",
    "expect({a:1}).to.have.property('a', 1)",
    "expect({a:1}).to.have.property('a').that.equals(1)",
    "expect({a:{b:2}}).to.have.nested.property('a.b')",
    "expect({a:{b:2}}).to.have.nested.property('a.b', 2)",
    "expect({a:[{b:2}]}).to.have.nested.property('a[0].b', 2)",
    "expect({a:{b:2}}).to.have.deep.property('a', {b:2})",
    "expect({a:1}).to.have.own.property('a')",
    "expect({a:1}).to.have.ownProperty('a')",
    "expect({a:1}).to.not.have.property('b')",
    "expect({a:{b:2}}).to.have.deep.nested.property('a', {b:2})",
    "expect({a:{b:2}}).to.have.nested.include({'a.b': 2})",
    "expect({a:1}).to.have.property('a').and.be.a('number')",
    "expect({a:1,b:2}).to.have.all.keys('a','b')",
    "expect({a:1,b:2}).to.have.any.keys('a','z')",
    "expect({a:1,b:2}).to.have.keys(['a','b'])",
    "expect({a:1,b:2}).to.contain.keys('a')",
    "expect({a:1,b:2}).to.include.all.keys('a')",
    "expect({a:1}).to.not.have.any.keys('z')",
    "expect({a:1,b:2}).to.have.all.keys({a:0,b:0})",
    // length
    "expect([1,2,3]).to.have.lengthOf(3)",
    "expect([1,2,3]).to.have.length(3)",
    "expect('abc').to.have.length(3)",
    "expect([1,2,3]).to.have.length.above(2)",
    "expect([1,2,3]).to.have.lengthOf.at.least(3)",
    "expect([1,2,3]).to.have.length.within(1,5)",
    "expect([1,2,3]).to.have.lengthOf.below(4)",
    "expect([1,2,3]).to.have.length.of.at.most(3)",
    "expect(new Set([1,2])).to.have.lengthOf(2)",
    "expect(new Map([[1,2]])).to.have.lengthOf(1)",
    "expect([]).to.have.lengthOf(0)",
    "expect([1]).to.have.a.lengthOf(1)",
    // numbers
    "expect(5).to.be.above(3)",
    "expect(5).to.be.greaterThan(3)",
    "expect(5).to.be.at.least(5)",
    "expect(5).to.be.below(9)",
    "expect(5).to.be.at.most(5)",
    "expect(5).to.be.within(1,9)",
    "expect(5).to.not.be.within(6,9)",
    "expect(1.5).to.be.closeTo(1, 0.6)",
    "expect(1.5).to.be.approximately(1, 0.6)",
    "expect(1.5).to.not.be.closeTo(5, 1)",
    "expect(Infinity).to.not.be.finite",
    "expect(5).to.be.finite",
    "expect(new Date(5)).to.be.above(new Date(1))",
    // types / values
    "expect('a').to.be.a('string')",
    "expect([]).to.be.an('array')",
    "expect({}).to.be.an('object')",
    "expect(null).to.be.a('null')",
    "expect(undefined).to.be.an('undefined')",
    "expect(() => {}).to.be.a('function')",
    "expect(/a/).to.be.a('regexp')",
    "expect(new Date()).to.be.a('date')",
    "expect(new Map()).to.be.a('map')",
    "expect(1).to.be.a('number')",
    "expect(true).to.be.a('boolean')",
    "expect(true).to.be.true",
    "expect(false).to.be.false",
    "expect(null).to.be.null",
    "expect(undefined).to.be.undefined",
    "expect(1).to.exist",
    "expect(null).to.not.exist",
    "expect('x').to.be.ok",
    "expect(0).to.not.be.ok",
    "expect([]).to.be.empty",
    "expect({}).to.be.empty",
    "expect('').to.be.empty",
    "expect(new Set()).to.be.empty",
    "expect([1]).to.not.be.empty",
    "expect(1).to.be.an.instanceof(Number) || expect(new Number(1)).to.be.an.instanceof(Number)",
    "expect([]).to.be.an.instanceOf(Array)",
    "expect(new Error('x')).to.be.instanceof(Error)",
    "expect(1).to.be.oneOf([1,2,3])",
    "expect(5).to.not.be.oneOf([1,2,3])",
    "expect({a:1}).to.be.oneOf([{a:1}].concat([{a:1}])) || true",
    "expect([1,2]).to.satisfy((a) => a.length === 2)",
    "expect(4).to.satisfy(function (n) { return n % 2 === 0; })",
    "expect(4).to.not.satisfy((n) => n % 2 === 1)",
    "expect(1).to.not.be.NaN",
    "expect(Object.freeze({})).to.be.frozen",
    "expect({}).to.be.extensible",
    "expect(Object.seal({})).to.be.sealed",
    "expect(function(){ return arguments; }()).to.be.arguments",
    // strings / regex
    "expect('foobar').to.match(/^foo/)",
    "expect('foobar').to.not.match(/^bar/)",
    "expect('foobar').to.have.string('bar')",
    "expect('foobar').to.not.have.string('baz')",
    "expect('foobar').to.contain('foo')",
    // functions
    "expect(() => { throw new Error('boom'); }).to.throw()",
    "expect(() => { throw new Error('boom'); }).to.throw(Error)",
    "expect(() => { throw new TypeError('boom'); }).to.throw(TypeError)",
    "expect(() => { throw new Error('boom'); }).to.throw('boom')",
    "expect(() => { throw new Error('boom'); }).to.throw(/bo+m/)",
    "expect(() => { throw new Error('boom'); }).to.throw(Error, 'boom')",
    "expect(() => { throw new Error('boom'); }).to.throw(Error, /boo/)",
    "expect(() => { throw new Error('boom'); }).to.throws(Error)",
    "expect(() => { throw new Error('boom'); }).to.Throw(Error)",
    "expect(() => {}).to.not.throw()",
    "expect(() => { throw new Error('boom'); }).to.not.throw(TypeError)",
    "expect({ f() {} }).to.respondTo('f')",
    "expect({ f() {} }).to.respondsTo('f')",
    "expect({ a: 1 }).to.not.respondTo('a')",
    "expect(class A { static m() {} }).itself.to.respondTo('m')",
    "expect(class A { m() {} }).to.respondTo('m')",
    // change / increase / decrease
    "(() => { const o = { n: 1 }; expect(() => { o.n++; }).to.increase(o, 'n'); })()",
    "(() => { const o = { n: 1 }; expect(() => { o.n--; }).to.decrease(o, 'n'); })()",
    "(() => { const o = { n: 1 }; expect(() => { o.n += 5; }).to.change(o, 'n'); })()",
    "(() => { const o = { n: 1 }; expect(() => { o.n += 5; }).to.increase(o, 'n').by(5); })()",
    "(() => { const o = { n: 5 }; expect(() => { o.n -= 2; }).to.decrease(o, 'n').by(2); })()",
    "(() => { let n = 1; expect(() => { n++; }).to.increase(() => n); })()",
    "(() => { let n = 1; expect(() => { n++; }).to.change(() => n).by(1); })()",
    "(() => { const o = { n: 1 }; expect(() => {}).to.not.change(o, 'n'); })()",
    "(() => { const o = { n: 1 }; expect(() => {}).to.not.increase(o, 'n'); })()",
    // chain words and messages
    "expect(1).to.be.been.is.that.which.and.has.have.with.at.of.same.but.does.still.also.equal(1)",
    "expect(1, 'custom message').to.equal(1)",
    "expect([1,2]).to.be.an('array').that.includes(2)",
    "expect({a:[1,2]}).to.have.property('a').with.lengthOf(2)",
    "expect({a:{b:1}}).to.have.property('a').that.is.an('object').and.has.property('b', 1)",
    "expect('x').to.be.a('string').and.equal('x')",
    // should style
    "'abc'.should.be.a('string')",
    "(1).should.equal(1)",
    "({a:1}).should.have.property('a', 1)",
    "[1,2].should.have.lengthOf(2)",
    "({a:1}).should.deep.equal({a:1})",
    "(1).should.not.equal(2)",
    "should.not.exist(null)",
    "should.exist(1)",
    "should.equal(1, 1)",
];

/// Every snippet must fail (with an assertion error).
const FAILING: &[&str] = &[
    "expect(1).to.equal(2)",
    "expect({a:1}).to.equal({a:1})",
    "expect({a:1}).to.deep.equal({a:2})",
    "expect([1,2,3]).to.include(5)",
    "expect([1,2,3]).to.have.members([1,2])",
    "expect([1,2,3]).to.have.ordered.members([3,2,1])",
    "expect({a:1}).to.have.property('b')",
    "expect({a:1}).to.have.property('a', 2)",
    "expect({a:{b:2}}).to.have.nested.property('a.c')",
    "expect({a:1}).to.have.all.keys('a','b')",
    "expect([1,2,3]).to.have.lengthOf(2)",
    "expect([1,2,3]).to.have.length.above(3)",
    "expect(5).to.be.below(3)",
    "expect(5).to.be.within(6,9)",
    "expect(1.5).to.be.closeTo(5, 1)",
    "expect(1).to.be.a('string')",
    "expect(1).to.be.oneOf([2,3])",
    "expect(3).to.satisfy((n) => n % 2 === 0)",
    "expect(() => {}).to.throw()",
    "expect(() => { throw new Error('boom'); }).to.not.throw()",
    "expect(() => { throw new Error('boom'); }).to.throw(TypeError)",
    "expect(() => { throw new Error('boom'); }).to.throw('other')",
    "expect({ a: 1 }).to.respondTo('a')",
    "(() => { const o = { n: 1 }; expect(() => {}).to.increase(o, 'n'); })()",
    "(() => { const o = { n: 1 }; expect(() => { o.n += 5; }).to.increase(o, 'n').by(2); })()",
    "(() => { const o = { n: 1 }; expect(() => { o.n++; }).to.decrease(o, 'n'); })()",
    "expect('x').to.be.empty && expect([1]).to.be.empty",
    "expect(null).to.exist",
    "expect(1, 'custom').to.equal(2)",
    "(1).should.equal(2)",
    "should.exist(null)",
];

#[test]
fn chai_forms_pass() {
    let mut code = String::from("const should = (function(){ const o = {}; return o; })();\n");
    // Provide Chai's should via the bundled library.
    code.push_str("const chai = require('chai'); chai.should();\nconst should2 = chai.should();\n");
    let _ = code;
    let mut script = String::from("const chai = require('chai');\nconst expect = pm.expect;\nconst should = chai.should();\n");
    for (i, s) in PASSING.iter().enumerate() {
        script.push_str(&format!(
            "pm.test({:?}, () => {{ {} }});\n",
            format!("{i}: {s}"),
            // Statement form so `expect(...)` chains and `should` both evaluate.
            s
        ));
    }
    let results = run(&script);
    let failed: Vec<_> = results
        .iter()
        .filter(|(_, st, _)| *st != TestStatus::Passed)
        .map(|(n, _, e)| format!("{n} -> {}", e.clone().unwrap_or_default()))
        .collect();
    assert!(failed.is_empty(), "{} failing:\n{}", failed.len(), failed.join("\n"));
}

#[test]
fn chai_forms_fail_when_they_should() {
    let mut script = String::from("const chai = require('chai');\nconst expect = pm.expect;\nconst should = chai.should();\n");
    for (i, s) in FAILING.iter().enumerate() {
        script.push_str(&format!(
            "pm.test({:?}, () => {{ {} }});\n",
            format!("{i}: {s}"),
            s
        ));
    }
    let results = run(&script);
    let passed: Vec<_> = results
        .iter()
        .filter(|(_, st, _)| *st == TestStatus::Passed)
        .map(|(n, _, _)| n.clone())
        .collect();
    assert!(passed.is_empty(), "should have failed:\n{}", passed.join("\n"));
}
