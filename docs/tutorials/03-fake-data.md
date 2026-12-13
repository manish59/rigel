# 3. Fake and dynamic data

Tests need data: a new user per run, an email nobody has used, a realistic address. Rigel
generates it three ways, all reproducible with a seed:

| Where | How | Example |
|---|---|---|
| Anywhere `{{ }}` works | Postman-style dynamic variables | `{{$randomEmail}}` |
| Inside an expression | `faker.*`, `random.*`, `seq()` | `{{ faker.city()\|upper }}` |
| In a script | `rigel.faker`, `rigel.run` | `rigel.faker.email("example.test")` |

Example: [`examples/tutorials/03-fake-data`](../../examples/tutorials/03-fake-data)

```sh
cd examples/tutorials/03-fake-data
rigel mock --from api.yaml --port 4010            # terminal 1
rigel run . -e local --trust --seed 42 -v         # terminal 2; -v prints what was generated
```

## A random person

```json
{
  "id": "{{$randomUUID}}",
  "first_name": "{{$randomFirstName}}",
  "last_name": "{{$randomLastName}}",
  "email": "{{$randomEmail}}",
  "phone": "{{$randomPhoneNumber}}",
  "job_title": "{{$randomJobTitle}}",
  "company": "{{$randomCompanyName}}",
  "address": {
    "street": "{{$randomStreetAddress}}",
    "city": "{{$randomCity}}",
    "country": "{{$randomCountryCode}}"
  },
  "age": {{ random.int(18, 90) }},
  "newsletter": {{$randomBoolean}},
  "favorite_color": "{{$randomHexColor}}",
  "last_ip": "{{$randomIP}}",
  "user_agent": "{{$randomUserAgent}}",
  "bio": "{{$randomLoremSentence}}",
  "signed_up_at": "{{$isoTimestamp}}",
  "birthday": "{{$randomDatePast}}"
}
```

Run with `--seed 42`, the test script prints the person it sent (clock fields left out):

```text
  [log] {"id":"bdd73226-2feb-4e95-a8ef-e333b266f103","first_name":"Mason","last_name":"Johnson","email":"ava.kowalski16@example.com","phone":"342-555-0179","job_title":"Internal Accounts Manager","company":"Wonka Works","address":{"street":"4565 Hill Road","city":"Newport","country":"CA"},"age":87,"newsletter":true,"favorite_color":"#73cc2f","last_ip":"69.206.44.209","user_agent":"Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1","bio":"Labore ex aliquip nulla irure quis velit excepteur non."}
```

Run it again with `--seed 42` and you get exactly the same line; `--seed 7` gives someone else
(`"first_name":"Grace","last_name":"Tanaka",...`). Every run report prints its seed
(`seed: 42 · run id: ...`), so a failure seen in CI can be replayed locally with the same data.

Safe by default: emails and URLs only use the reserved `example.com`, `example.org` and
`example.net` domains, and phone numbers use the `555-01xx` range reserved for fiction, so test
data never reaches a real inbox or phone.

## Unique data per run

Random is not the same as unique. For values that must never collide between runs (sign-up
emails, usernames, order numbers), include the run id:

```json
{
  "email": "run-{{$runId}}+{{ seq() }}@example.test",
  "username": "{{ faker.first_name()|lower }}-{{ random.string(6)|lower }}",
  "order_number": "{{ 'PLE' ~ random.int(1, 9) ~ random.digits(6) }}"
}
```

- `{{$runId}}` is 8 hex characters, new for every run (also `rigel.run.id` in scripts). It also
  makes leftovers of a crashed run easy to find and delete.
- `seq()` counts 1, 2, 3 ... across the whole run.
- In scripts: `rigel.run.email("bob")` is `run-<id>+bob@test.local`, `rigel.run.name("tenant")` is
  `tenant-<id>`.

## Seeding

| Run | What is reproducible |
|---|---|
| `rigel run --seed N` | every `{{$random...}}`, `{{$guid}}`, `random.*`, `faker.*` and `rigel.faker` value |
| `rigel load --seed N` | faker data and think times in a load test |
| no seed | a random seed, printed at the end of the run |

Clock-based values (`$timestamp`, `$isoTimestamp`, `$randomDate*`) follow the clock, and the run
id is always new. In parallel folders (`--parallel`) the order of draws can change, so seeded
values are only reproducible in sequential folders.

## Every dynamic variable

Rigel supports Postman's dynamic variables (104 of them; Postman's image-URL ones such as
`$randomAvatarImage` are left out because they point at third-party sites). Each is also
available as a `faker` method inside expressions: `{{$randomJobTitle}}` is
`{{ faker.job_title() }}` (or `faker.jobTitle()`), `{{$randomIP}}` is `{{ faker.ip() }}`.

The request `03 Every dynamic variable` sends all of them, one per line; these samples come from
`rigel run . -e local --trust --seed 42 -v --folder "03 Every dynamic variable"`:

**Common**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$guid}}` | `bdd73226-2feb-4e95-a8ef-e333b266f103` |
| `{{$randomUUID}}` | `47526757-130f-4f52-981c-e1ff0e4ae394` |
| `{{$timestamp}}` | `1796338624` |
| `{{$isoTimestamp}}` | `2026-12-03T22:57:04.534Z` |
| `{{$runId}}` | `bfaf1d5a` |

**Text, numbers and colors**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomAlphaNumeric}}` | `c` |
| `{{$randomBoolean}}` | `false` |
| `{{$randomInt}}` | `179` |
| `{{$randomColor}}` | `black` |
| `{{$randomHexColor}}` | `#cdc078` |
| `{{$randomAbbreviation}}` | `USB` |

**Internet and IP addresses**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomIP}}` | `231.184.145.43` |
| `{{$randomIPV6}}` | `a49:ee9b:be4:9ed2:2e9c:a4dd:5487:834c` |
| `{{$randomMACAddress}}` | `19:95:a5:f2:a5:3e` |
| `{{$randomPassword}}` | `UTP6tUFeOVO8ku1` |
| `{{$randomLocale}}` | `fr` |
| `{{$randomUserAgent}}` | `Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML...` |
| `{{$randomProtocol}}` | `http` |
| `{{$randomSemver}}` | `7.8.0` |

**Names**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomFirstName}}` | `Ethan` |
| `{{$randomLastName}}` | `Kim` |
| `{{$randomFullName}}` | `Lucas Tanaka` |
| `{{$randomNamePrefix}}` | `Mr.` |
| `{{$randomNameSuffix}}` | `Sr.` |

**Profession**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomJobArea}}` | `Program` |
| `{{$randomJobDescriptor}}` | `Corporate` |
| `{{$randomJobTitle}}` | `Central Applications Administrator` |
| `{{$randomJobType}}` | `Technician` |

**Phone, address and location**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomPhoneNumber}}` | `945-555-0114` |
| `{{$randomPhoneNumberExt}}` | `23-476-555-0199` |
| `{{$randomCity}}` | `Fairview` |
| `{{$randomStreetName}}` | `Spring Street` |
| `{{$randomStreetAddress}}` | `9080 Hill Way` |
| `{{$randomCountry}}` | `Poland` |
| `{{$randomCountryCode}}` | `FR` |
| `{{$randomLatitude}}` | `-39.2548` |
| `{{$randomLongitude}}` | `122.4376` |

**Finance**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomBankAccount}}` | `92396654` |
| `{{$randomBankAccountName}}` | `Investment Account` |
| `{{$randomCreditCardMask}}` | `1809` |
| `{{$randomBankAccountBic}}` | `LJELIEBZ` |
| `{{$randomBankAccountIban}}` | `DE35555884441463794778` |
| `{{$randomTransactionType}}` | `withdrawal` |
| `{{$randomCurrencyCode}}` | `AUD` |
| `{{$randomCurrencyName}}` | `Naira` |
| `{{$randomCurrencySymbol}}` | `¥` |
| `{{$randomBitcoin}}` | `3PyTohMu6BM2zwS7WEPSCSpMPgcygjAY` |

**Business**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomCompanyName}}` | `Stark Partners` |
| `{{$randomCompanySuffix}}` | `LLC` |
| `{{$randomBs}}` | `optimize one-to-one markets` |
| `{{$randomBsAdjective}}` | `value-added` |
| `{{$randomBsBuzz}}` | `streamline` |
| `{{$randomBsNoun}}` | `solutions` |
| `{{$randomCatchPhrase}}` | `Enhanced holistic benchmark` |
| `{{$randomCatchPhraseAdjective}}` | `Synchronized` |
| `{{$randomCatchPhraseDescriptor}}` | `bi-directional` |
| `{{$randomCatchPhraseNoun}}` | `array` |

**Databases**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomDatabaseColumn}}` | `updatedAt` |
| `{{$randomDatabaseType}}` | `set` |
| `{{$randomDatabaseCollation}}` | `ascii_bin` |
| `{{$randomDatabaseEngine}}` | `MEMORY` |

**Dates**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomDateFuture}}` | `2027-07-16T02:28:02.001Z` |
| `{{$randomDatePast}}` | `2026-08-28T00:48:16.837Z` |
| `{{$randomDateRecent}}` | `2026-12-03T01:00:56.886Z` |
| `{{$randomWeekday}}` | `Thursday` |
| `{{$randomMonth}}` | `March` |

**Domains, emails and usernames**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomDomainName}}` | `virtual-bandwidth.example` |
| `{{$randomDomainSuffix}}` | `info` |
| `{{$randomDomainWord}}` | `mobile-bandwidth` |
| `{{$randomEmail}}` | `noah.khan47@example.com` |
| `{{$randomExampleEmail}}` | `emma.miller14@example.net` |
| `{{$randomUserName}}` | `Omar.Kim0` |
| `{{$randomUrl}}` | `https://auxiliary-harddrive.example.net` |

**Files and directories**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomFileName}}` | `array_culpa.woff2` |
| `{{$randomFileType}}` | `application` |
| `{{$randomFileExt}}` | `xml` |
| `{{$randomCommonFileName}}` | `protocol_velit.gif` |
| `{{$randomCommonFileType}}` | `audio` |
| `{{$randomCommonFileExt}}` | `pdf` |
| `{{$randomFilePath}}` | `/home/firewall_aliquip.txt` |
| `{{$randomDirectoryPath}}` | `/tmp` |
| `{{$randomMimeType}}` | `text/csv` |

**Stores**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomPrice}}` | `858.38` |
| `{{$randomProduct}}` | `Chair` |
| `{{$randomProductAdjective}}` | `Sleek` |
| `{{$randomProductMaterial}}` | `Wooden` |
| `{{$randomProductName}}` | `Practical Plastic Gloves` |
| `{{$randomDepartment}}` | `Toys` |

**Grammar**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomNoun}}` | `transmitter` |
| `{{$randomVerb}}` | `transmit` |
| `{{$randomIngverb}}` | `connecting` |
| `{{$randomAdjective}}` | `bluetooth` |
| `{{$randomWord}}` | `feed` |
| `{{$randomWords}}` | `microchip array` |
| `{{$randomPhrase}}` | `If we quantify the capacitor, we can get to the multi-byte hard dri...` |

**Lorem ipsum**

| Variable | Sample (`--seed 42`) |
|---|---|
| `{{$randomLoremWord}}` | `tempor` |
| `{{$randomLoremWords}}` | `consectetur lorem mollit` |
| `{{$randomLoremSentence}}` | `Velit reprehenderit sit officia ea.` |
| `{{$randomLoremSentences}}` | `Fugiat aute ut aliquip. Duis amet velit esse sint. Non est commodo ...` |
| `{{$randomLoremParagraph}}` | `Sit sed quis veniam. Aliquip non proident culpa ipsum veniam culpa....` |
| `{{$randomLoremParagraphs}}` | `Tempor incididunt pariatur culpa id exercitation. Nostrud mollit oc...` |
| `{{$randomLoremText}}` | `Amet et enim nostrud. Voluptate mollit nisi esse nisi consectetur l...` |
| `{{$randomLoremSlug}}` | `sed-esse-mollit` |
| `{{$randomLoremLines}}` | `Anim ullamco do ipsum.` |

`$randomCurrencyCode`, `$randomCurrencyName` and `$randomCurrencySymbol` are drawn
independently (as in Postman); pick one currency with
`{% set c = random.choice(["USD", "EUR"]) %}` in a body with blocks if they must agree.
`$randomBankAccountIban` has a valid ISO 13616 check digit, so validators accept it.

## In scripts: `rigel.faker`

```js
rigel.faker.name();  rigel.faker.firstName();  rigel.faker.email("example.test");
rigel.faker.uuid();  rigel.faker.int(18, 90);  rigel.faker.digits(6);  rigel.faker.choice(["a", "b"]);
```

`rigel.faker` is seeded by the same `--seed`. Its word lists are smaller than the template set
(it has no cities, jobs or addresses); for anything beyond names, emails and numbers, generate in the
template (`{{$randomCity}}`) or set a variable from a template.

## In the desktop app

Dynamic variables work the same in the app: write `{{$randomEmail}}` in the URL bar, a header
or the body and send. Hover a `{{...}}` in the URL bar to see a sample value. Open the
**Console** (Cmd+Alt+C) to see `console.log` output from scripts, such as the person printed
above. (There is no `{{$` autocomplete in the editor yet.)

Next: [Scripts and tests](04-scripts-and-tests.md).
