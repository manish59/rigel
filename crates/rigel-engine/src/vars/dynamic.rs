//! Postman-compatible `{{$random…}}` generators with small built-in word lists.
//!
//! Every generator draws from a [`Draw`] source, so a seeded run (`--seed`)
//! produces the same values. Emails and URLs only use the reserved
//! `example.*` domains (RFC 2606), so generated data never reaches a real inbox.

/// A source of uniform random numbers.
pub(crate) trait Draw {
    /// Uniform value in `0..n` (`n > 0`).
    fn below(&mut self, n: u64) -> u64;
}

/// splitmix64 stream, seeded once per generated value.
pub(crate) struct SplitMix(pub(crate) u64);

impl Draw for SplitMix {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        ((u128::from(z) * u128::from(n)) >> 64) as u64
    }
}

/// Every `$name` [`generate`] understands (without the `$`), for autocomplete
/// and docs. `guid`, `randomUUID`, `timestamp`, `isoTimestamp` and `runId` are
/// handled by [`crate::vars::dynamic_var`] itself.
pub const NAMES: &[&str] = &[
    // Common
    "guid",
    "randomUUID",
    "timestamp",
    "isoTimestamp",
    "runId",
    // Text, numbers and colors
    "randomAlphaNumeric",
    "randomBoolean",
    "randomInt",
    "randomColor",
    "randomHexColor",
    "randomAbbreviation",
    // Internet and IP addresses
    "randomIP",
    "randomIPV6",
    "randomMACAddress",
    "randomPassword",
    "randomLocale",
    "randomUserAgent",
    "randomProtocol",
    "randomSemver",
    // Names
    "randomFirstName",
    "randomLastName",
    "randomFullName",
    "randomNamePrefix",
    "randomNameSuffix",
    // Profession
    "randomJobArea",
    "randomJobDescriptor",
    "randomJobTitle",
    "randomJobType",
    // Phone, address and location
    "randomPhoneNumber",
    "randomPhoneNumberExt",
    "randomCity",
    "randomStreetName",
    "randomStreetAddress",
    "randomCountry",
    "randomCountryCode",
    "randomLatitude",
    "randomLongitude",
    // Finance
    "randomBankAccount",
    "randomBankAccountName",
    "randomCreditCardMask",
    "randomBankAccountBic",
    "randomBankAccountIban",
    "randomTransactionType",
    "randomCurrencyCode",
    "randomCurrencyName",
    "randomCurrencySymbol",
    "randomBitcoin",
    // Business
    "randomCompanyName",
    "randomCompanySuffix",
    "randomBs",
    "randomBsAdjective",
    "randomBsBuzz",
    "randomBsNoun",
    "randomCatchPhrase",
    "randomCatchPhraseAdjective",
    "randomCatchPhraseDescriptor",
    "randomCatchPhraseNoun",
    // Databases
    "randomDatabaseColumn",
    "randomDatabaseType",
    "randomDatabaseCollation",
    "randomDatabaseEngine",
    // Dates
    "randomDateFuture",
    "randomDatePast",
    "randomDateRecent",
    "randomWeekday",
    "randomMonth",
    // Domains, emails and usernames
    "randomDomainName",
    "randomDomainSuffix",
    "randomDomainWord",
    "randomEmail",
    "randomExampleEmail",
    "randomUserName",
    "randomUrl",
    // Files and directories
    "randomFileName",
    "randomFileType",
    "randomFileExt",
    "randomCommonFileName",
    "randomCommonFileType",
    "randomCommonFileExt",
    "randomFilePath",
    "randomDirectoryPath",
    "randomMimeType",
    // Stores
    "randomPrice",
    "randomProduct",
    "randomProductAdjective",
    "randomProductMaterial",
    "randomProductName",
    "randomDepartment",
    // Grammar
    "randomNoun",
    "randomVerb",
    "randomIngverb",
    "randomAdjective",
    "randomWord",
    "randomWords",
    "randomPhrase",
    // Lorem ipsum
    "randomLoremWord",
    "randomLoremWords",
    "randomLoremSentence",
    "randomLoremSentences",
    "randomLoremParagraph",
    "randomLoremParagraphs",
    "randomLoremText",
    "randomLoremSlug",
    "randomLoremLines",
];

pub(crate) const FIRST: &[&str] = &[
    "Ava", "Liam", "Noah", "Emma", "Olivia", "Mason", "Sophia", "Lucas", "Mia", "Ethan", "Amelia",
    "Aarav", "Priya", "Chen", "Yuki", "Omar", "Sofia", "Mateo", "Zara", "Ivan", "Grace", "Alan",
    "Ada", "Linus", "Fatima", "Kwame", "Ingrid", "Diego", "Hana", "Leo",
];
pub(crate) const LAST: &[&str] = &[
    "Smith",
    "Johnson",
    "Brown",
    "Garcia",
    "Miller",
    "Davis",
    "Patel",
    "Kim",
    "Nguyen",
    "Rossi",
    "Tanaka",
    "Silva",
    "Khan",
    "Novak",
    "Larsen",
    "Ortiz",
    "Cohen",
    "Murphy",
    "Weber",
    "Ito",
    "Okafor",
    "Lindqvist",
    "Moreau",
    "Haddad",
    "Kowalski",
];
const PREFIX: &[&str] = &["Mr.", "Mrs.", "Ms.", "Miss", "Dr."];
const SUFFIX: &[&str] = &["Jr.", "Sr.", "I", "II", "III", "IV", "V", "MD", "PhD"];
const JOB_DESCRIPTOR: &[&str] = &[
    "Lead",
    "Senior",
    "Direct",
    "Corporate",
    "Dynamic",
    "Future",
    "Product",
    "National",
    "Regional",
    "District",
    "Central",
    "Global",
    "Principal",
    "Internal",
];
const JOB_AREA: &[&str] = &[
    "Solutions",
    "Program",
    "Brand",
    "Security",
    "Research",
    "Marketing",
    "Directives",
    "Implementation",
    "Integration",
    "Functionality",
    "Response",
    "Paradigm",
    "Tactics",
    "Identity",
    "Markets",
    "Group",
    "Division",
    "Applications",
    "Optimization",
    "Operations",
    "Infrastructure",
    "Data",
    "Quality",
    "Accounts",
];
const JOB_TYPE: &[&str] = &[
    "Supervisor",
    "Associate",
    "Executive",
    "Liaison",
    "Officer",
    "Manager",
    "Engineer",
    "Specialist",
    "Director",
    "Coordinator",
    "Administrator",
    "Architect",
    "Analyst",
    "Designer",
    "Planner",
    "Developer",
    "Producer",
    "Consultant",
    "Assistant",
    "Strategist",
    "Technician",
];
const CITIES: &[&str] = &[
    "Springfield",
    "Riverton",
    "Fairview",
    "Georgetown",
    "Madison",
    "Clinton",
    "Salem",
    "Ashland",
    "Franklin",
    "Greenville",
    "Bristol",
    "Oakdale",
    "Lakeside",
    "Milton",
    "Newport",
    "Kingston",
];
const STREETS: &[&str] = &[
    "Maple", "Oak", "Cedar", "Pine", "Elm", "Lake", "Hill", "Park", "River", "Sunset", "Willow",
    "Highland", "Meadow", "Church", "Mill", "Spring",
];
const STREET_KINDS: &[&str] = &[
    "Street",
    "Avenue",
    "Road",
    "Boulevard",
    "Lane",
    "Way",
    "Drive",
    "Court",
];
/// `(name, ISO 3166-1 alpha-2 code)`.
const COUNTRIES: &[(&str, &str)] = &[
    ("United States", "US"),
    ("Canada", "CA"),
    ("Mexico", "MX"),
    ("Brazil", "BR"),
    ("Argentina", "AR"),
    ("United Kingdom", "GB"),
    ("Ireland", "IE"),
    ("France", "FR"),
    ("Germany", "DE"),
    ("Spain", "ES"),
    ("Italy", "IT"),
    ("Netherlands", "NL"),
    ("Sweden", "SE"),
    ("Norway", "NO"),
    ("Poland", "PL"),
    ("Nigeria", "NG"),
    ("Kenya", "KE"),
    ("South Africa", "ZA"),
    ("Egypt", "EG"),
    ("India", "IN"),
    ("Japan", "JP"),
    ("South Korea", "KR"),
    ("Vietnam", "VN"),
    ("Australia", "AU"),
    ("New Zealand", "NZ"),
];
const LOCALES: &[&str] = &[
    "en", "fr", "de", "es", "it", "pt", "nl", "sv", "pl", "ja", "ko", "zh", "hi", "ar", "ru", "tr",
];
const COLORS: &[&str] = &[
    "red",
    "orange",
    "yellow",
    "green",
    "blue",
    "indigo",
    "violet",
    "teal",
    "cyan",
    "magenta",
    "lime",
    "olive",
    "maroon",
    "navy",
    "purple",
    "silver",
    "gold",
    "plum",
    "orchid",
    "salmon",
    "turquoise",
    "lavender",
    "white",
    "black",
];
const ABBREVIATIONS: &[&str] = &[
    "HTTP", "TCP", "SQL", "JSON", "XML", "CSS", "HTML", "SMTP", "SSL", "TLS", "RAM", "USB", "PCI",
    "AGP", "SAS", "SCSI", "FTP", "SSD", "GB", "EXE", "COM", "IB", "ADP", "THX", "JBOD",
];
const USER_AGENTS: &[&str] = &[
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_5) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Safari/605.1.15",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
    "Mozilla/5.0 (X11; Linux x86_64; rv:127.0) Gecko/20100101 Firefox/127.0",
    "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1",
    "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 Edg/126.0.0.0",
    "curl/8.7.1",
];
const ACCOUNT_NAMES: &[&str] = &[
    "Checking Account",
    "Savings Account",
    "Money Market Account",
    "Investment Account",
    "Credit Card Account",
    "Personal Loan Account",
    "Home Loan Account",
    "Auto Loan Account",
];
const TRANSACTION_TYPES: &[&str] = &["deposit", "withdrawal", "payment", "invoice"];
/// `(code, name, symbol)`.
const CURRENCIES: &[(&str, &str, &str)] = &[
    ("USD", "US Dollar", "$"),
    ("EUR", "Euro", "€"),
    ("GBP", "Pound Sterling", "£"),
    ("JPY", "Yen", "¥"),
    ("INR", "Indian Rupee", "₹"),
    ("CNY", "Yuan Renminbi", "¥"),
    ("CAD", "Canadian Dollar", "$"),
    ("AUD", "Australian Dollar", "$"),
    ("CHF", "Swiss Franc", "CHF"),
    ("SEK", "Swedish Krona", "kr"),
    ("BRL", "Brazilian Real", "R$"),
    ("KRW", "Won", "₩"),
    ("NGN", "Naira", "₦"),
    ("MXN", "Mexican Peso", "$"),
];
const COMPANY_A: &[&str] = &[
    "Acme",
    "Globex",
    "Initech",
    "Umbrella",
    "Hooli",
    "Stark",
    "Wayne",
    "Vandelay",
    "Soylent",
    "Cyberdyne",
    "Tyrell",
    "Wonka",
    "Gringotts",
    "Monarch",
];
const COMPANY_SUFFIX: &[&str] = &["Inc", "LLC", "Group", "and Sons", "Ltd", "Co"];
const COMPANY_B: &[&str] = &[
    "Systems",
    "Labs",
    "Industries",
    "Group",
    "Holdings",
    "Works",
    "Partners",
];
const BS_VERB: &[&str] = &[
    "implement",
    "utilize",
    "integrate",
    "streamline",
    "optimize",
    "evolve",
    "transform",
    "embrace",
    "enable",
    "orchestrate",
    "leverage",
    "reinvent",
    "aggregate",
    "architect",
    "enhance",
    "incentivize",
    "scale",
    "synergize",
];
const BS_ADJECTIVE: &[&str] = &[
    "clicks-and-mortar",
    "value-added",
    "vertical",
    "proactive",
    "robust",
    "revolutionary",
    "scalable",
    "leading-edge",
    "innovative",
    "intuitive",
    "strategic",
    "e-business",
    "mission-critical",
    "sticky",
    "one-to-one",
    "24/7",
    "end-to-end",
    "global",
    "frictionless",
    "real-time",
];
const BS_NOUN: &[&str] = &[
    "synergies",
    "web-readiness",
    "paradigms",
    "markets",
    "partnerships",
    "infrastructures",
    "platforms",
    "initiatives",
    "channels",
    "eyeballs",
    "communities",
    "ROI",
    "solutions",
    "action-items",
    "portals",
    "niches",
    "technologies",
    "content",
    "supply-chains",
    "deliverables",
];
const CP_ADJECTIVE: &[&str] = &[
    "Adaptive",
    "Advanced",
    "Automated",
    "Balanced",
    "Business-focused",
    "Centralized",
    "Cloned",
    "Compatible",
    "Configurable",
    "Cross-platform",
    "Customer-focused",
    "Decentralized",
    "Distributed",
    "Enhanced",
    "Ergonomic",
    "Fully-configurable",
    "Innovative",
    "Integrated",
    "Managed",
    "Open-source",
    "Optimized",
    "Persistent",
    "Profound",
    "Re-engineered",
    "Secured",
    "Synchronized",
    "Universal",
    "User-friendly",
];
const CP_DESCRIPTOR: &[&str] = &[
    "24 hour",
    "asymmetric",
    "bi-directional",
    "client-driven",
    "context-sensitive",
    "dynamic",
    "executive",
    "fault-tolerant",
    "global",
    "heuristic",
    "holistic",
    "interactive",
    "local",
    "mission-critical",
    "modular",
    "multi-tasking",
    "next generation",
    "real-time",
    "scalable",
    "stable",
    "systematic",
    "zero tolerance",
];
const CP_NOUN: &[&str] = &[
    "ability",
    "access",
    "adapter",
    "algorithm",
    "alliance",
    "analyzer",
    "application",
    "approach",
    "architecture",
    "array",
    "artificial intelligence",
    "benchmark",
    "capability",
    "circuit",
    "complexity",
    "database",
    "encoding",
    "firmware",
    "framework",
    "hierarchy",
    "info-mediaries",
    "interface",
    "middleware",
    "model",
    "moratorium",
    "neural-net",
    "paradigm",
    "policy",
    "protocol",
    "service-desk",
    "software",
    "solution",
    "throughput",
    "toolset",
];
const DB_COLUMNS: &[&str] = &[
    "id",
    "title",
    "name",
    "email",
    "phone",
    "token",
    "group",
    "category",
    "password",
    "comment",
    "avatar",
    "status",
    "createdAt",
    "updatedAt",
];
const DB_TYPES: &[&str] = &[
    "int",
    "varchar",
    "text",
    "date",
    "datetime",
    "tinyint",
    "time",
    "timestamp",
    "smallint",
    "mediumint",
    "bigint",
    "decimal",
    "float",
    "double",
    "real",
    "bit",
    "boolean",
    "serial",
    "blob",
    "binary",
    "enum",
    "set",
    "geometry",
    "point",
];
const DB_COLLATIONS: &[&str] = &[
    "utf8_unicode_ci",
    "utf8_general_ci",
    "utf8_bin",
    "ascii_bin",
    "ascii_general_ci",
    "cp1250_bin",
    "cp1250_general_ci",
    "utf8mb4_0900_ai_ci",
];
const DB_ENGINES: &[&str] = &["InnoDB", "MyISAM", "MEMORY", "CSV", "BLACKHOLE", "ARCHIVE"];
const MONTHS: &[&str] = &[
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: &[&str] = &[
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
/// Reserved example domains (RFC 2606): never a real inbox or site.
const EXAMPLE_DOMAINS: &[&str] = &["example.com", "example.org", "example.net"];
const DOMAIN_SUFFIX: &[&str] = &["com", "org", "net", "io", "info", "biz", "name"];
/// `(mime type, extension)` of common files.
const COMMON_FILES: &[(&str, &str)] = &[
    ("application/pdf", "pdf"),
    ("application/json", "json"),
    ("text/plain", "txt"),
    ("text/csv", "csv"),
    ("text/html", "html"),
    ("image/png", "png"),
    ("image/jpeg", "jpeg"),
    ("image/gif", "gif"),
    ("audio/mpeg", "mp3"),
    ("audio/wav", "wav"),
    ("video/mp4", "mp4"),
];
/// `(mime type, extension)` of less common files.
const OTHER_FILES: &[(&str, &str)] = &[
    ("application/xml", "xml"),
    ("application/zip", "zip"),
    ("application/gzip", "gz"),
    ("application/x-tar", "tar"),
    ("application/vnd.ms-excel", "xls"),
    ("application/msword", "doc"),
    ("application/rtf", "rtf"),
    ("application/yaml", "yaml"),
    ("text/markdown", "md"),
    ("image/svg+xml", "svg"),
    ("image/webp", "webp"),
    ("font/woff2", "woff2"),
];
const DIRECTORIES: &[&str] = &[
    "/usr", "/etc", "/var", "/opt", "/home", "/srv", "/tmp", "/lib", "/bin", "/mnt", "/boot",
];
const PRODUCT_ADJECTIVE: &[&str] = &[
    "Small",
    "Ergonomic",
    "Rustic",
    "Intelligent",
    "Gorgeous",
    "Incredible",
    "Fantastic",
    "Practical",
    "Sleek",
    "Awesome",
    "Generic",
    "Handcrafted",
    "Handmade",
    "Licensed",
    "Refined",
    "Unbranded",
    "Tasty",
];
const PRODUCT_MATERIAL: &[&str] = &[
    "Steel", "Wooden", "Concrete", "Plastic", "Cotton", "Granite", "Rubber", "Metal", "Soft",
    "Fresh", "Frozen",
];
const PRODUCTS: &[&str] = &[
    "Chair", "Car", "Computer", "Keyboard", "Mouse", "Bike", "Ball", "Gloves", "Pants", "Shirt",
    "Table", "Shoes", "Hat", "Towels", "Soap", "Tuna", "Chicken", "Fish", "Cheese", "Bacon",
    "Pizza", "Salad", "Sausages", "Chips",
];
const DEPARTMENTS: &[&str] = &[
    "Books",
    "Movies",
    "Music",
    "Games",
    "Electronics",
    "Computers",
    "Home",
    "Garden",
    "Tools",
    "Grocery",
    "Health",
    "Beauty",
    "Toys",
    "Kids",
    "Baby",
    "Clothing",
    "Shoes",
    "Jewelery",
    "Sports",
    "Outdoors",
    "Automotive",
    "Industrial",
];
const NOUNS: &[&str] = &[
    "driver",
    "protocol",
    "bandwidth",
    "panel",
    "microchip",
    "program",
    "port",
    "card",
    "array",
    "interface",
    "system",
    "sensor",
    "firewall",
    "hard drive",
    "pixel",
    "alarm",
    "feed",
    "monitor",
    "application",
    "transmitter",
    "bus",
    "circuit",
    "capacitor",
    "matrix",
];
const VERBS: &[&str] = &[
    "back up",
    "bypass",
    "hack",
    "override",
    "compress",
    "copy",
    "navigate",
    "index",
    "connect",
    "generate",
    "quantify",
    "calculate",
    "synthesize",
    "input",
    "transmit",
    "program",
    "reboot",
    "parse",
];
const ING_VERBS: &[&str] = &[
    "backing up",
    "bypassing",
    "hacking",
    "overriding",
    "compressing",
    "copying",
    "navigating",
    "indexing",
    "connecting",
    "generating",
    "quantifying",
    "calculating",
    "synthesizing",
    "transmitting",
    "programming",
    "parsing",
];
const ADJECTIVES: &[&str] = &[
    "auxiliary",
    "primary",
    "back-end",
    "digital",
    "open-source",
    "virtual",
    "cross-platform",
    "redundant",
    "online",
    "haptic",
    "multi-byte",
    "bluetooth",
    "wireless",
    "1080p",
    "neural",
    "optical",
    "solid state",
    "mobile",
];
const LOREM: &[&str] = &[
    "lorem",
    "ipsum",
    "dolor",
    "sit",
    "amet",
    "consectetur",
    "adipiscing",
    "elit",
    "sed",
    "do",
    "eiusmod",
    "tempor",
    "incididunt",
    "ut",
    "labore",
    "et",
    "dolore",
    "magna",
    "aliqua",
    "enim",
    "ad",
    "minim",
    "veniam",
    "quis",
    "nostrud",
    "exercitation",
    "ullamco",
    "laboris",
    "nisi",
    "aliquip",
    "ex",
    "ea",
    "commodo",
    "consequat",
    "duis",
    "aute",
    "irure",
    "in",
    "reprehenderit",
    "voluptate",
    "velit",
    "esse",
    "cillum",
    "fugiat",
    "nulla",
    "pariatur",
    "excepteur",
    "sint",
    "occaecat",
    "cupidatat",
    "non",
    "proident",
    "sunt",
    "culpa",
    "qui",
    "officia",
    "deserunt",
    "mollit",
    "anim",
    "id",
    "est",
    "laborum",
];

fn pick<'a, D: Draw + ?Sized>(r: &mut D, list: &[&'a str]) -> &'a str {
    list[r.below(list.len() as u64) as usize]
}

fn pick_t<'a, T, D: Draw + ?Sized>(r: &mut D, list: &'a [T]) -> &'a T {
    &list[r.below(list.len() as u64) as usize]
}

/// Inclusive integer in `lo..=hi`.
fn int<D: Draw + ?Sized>(r: &mut D, lo: u64, hi: u64) -> u64 {
    lo + r.below(hi - lo + 1)
}

fn chars<D: Draw + ?Sized>(r: &mut D, set: &[u8], n: usize) -> String {
    (0..n)
        .map(|_| char::from(set[r.below(set.len() as u64) as usize]))
        .collect()
}

fn digits<D: Draw + ?Sized>(r: &mut D, n: usize) -> String {
    chars(r, b"0123456789", n)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn lorem_words<D: Draw + ?Sized>(r: &mut D, n: u64) -> String {
    (0..n).map(|_| pick(r, LOREM)).collect::<Vec<_>>().join(" ")
}

fn lorem_sentence<D: Draw + ?Sized>(r: &mut D) -> String {
    let n = int(r, 4, 10);
    format!("{}.", capitalize(&lorem_words(r, n)))
}

fn lorem_sentences<D: Draw + ?Sized>(r: &mut D, lo: u64, hi: u64) -> String {
    let n = int(r, lo, hi);
    (0..n)
        .map(|_| lorem_sentence(r))
        .collect::<Vec<_>>()
        .join(" ")
}

fn lorem_paragraph<D: Draw + ?Sized>(r: &mut D) -> String {
    lorem_sentences(r, 3, 6)
}

fn user_name<D: Draw + ?Sized>(r: &mut D) -> String {
    let first = pick(r, FIRST);
    let last = pick(r, LAST);
    match r.below(3) {
        0 => format!("{first}.{last}{}", r.below(100)),
        1 => format!("{first}_{last}"),
        _ => format!("{first}{}", r.below(1000)),
    }
}

fn email<D: Draw + ?Sized>(r: &mut D) -> String {
    let first = pick(r, FIRST).to_lowercase();
    let last = pick(r, LAST).to_lowercase();
    let n = r.below(100);
    format!("{first}.{last}{n}@{}", pick(r, EXAMPLE_DOMAINS))
}

fn domain_word<D: Draw + ?Sized>(r: &mut D) -> String {
    let a = pick(r, ADJECTIVES)
        .replace([' ', '-'], "")
        .to_ascii_lowercase();
    format!(
        "{a}-{}",
        pick(r, NOUNS).replace(' ', "").to_ascii_lowercase()
    )
}

fn file_name<D: Draw + ?Sized>(r: &mut D, ext: &str) -> String {
    let w = pick(r, NOUNS).replace(' ', "_");
    format!("{w}_{}.{ext}", pick(r, LOREM))
}

/// ISO-8601 for `now_ms + offset_ms`.
fn date_at(now_ms: i64, offset_ms: i64) -> String {
    super::iso8601(now_ms.saturating_add(offset_ms))
}

/// `DE` IBAN with a valid ISO 7064 mod-97 check: bank code (8) + account (10).
fn iban<D: Draw + ?Sized>(r: &mut D) -> String {
    let bban = digits(r, 18);
    // Move "DE00" to the end and turn letters into numbers (D=13, E=14).
    let numeric = format!("{bban}131400");
    let rem = numeric
        .bytes()
        .fold(0u32, |acc, b| (acc * 10 + u32::from(b - b'0')) % 97);
    format!("DE{:02}{bban}", 98 - rem)
}

/// Generate `$name`. `None` for names this module does not know.
pub(crate) fn generate<D: Draw + ?Sized>(name: &str, r: &mut D, now_ms: i64) -> Option<String> {
    const HEX: &[u8] = b"0123456789abcdef";
    const ALNUM: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    const PASSWORD: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    const BASE58: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    const DAY_MS: i64 = 86_400_000;
    Some(match name {
        // Text, numbers and colors
        "randomAlphaNumeric" => chars(r, ALNUM, 1),
        "randomBoolean" => (r.below(2) == 1).to_string(),
        "randomInt" => r.below(1001).to_string(),
        "randomColor" => pick(r, COLORS).to_owned(),
        "randomHexColor" => format!("#{}", chars(r, HEX, 6)),
        "randomAbbreviation" => pick(r, ABBREVIATIONS).to_owned(),
        // Internet and IP addresses
        "randomIP" => format!(
            "{}.{}.{}.{}",
            int(r, 1, 254),
            r.below(256),
            r.below(256),
            int(r, 1, 254)
        ),
        "randomIPV6" => (0..8)
            .map(|_| format!("{:x}", r.below(0x1_0000)))
            .collect::<Vec<_>>()
            .join(":"),
        "randomMACAddress" => (0..6)
            .map(|_| format!("{:02x}", r.below(256)))
            .collect::<Vec<_>>()
            .join(":"),
        "randomPassword" => chars(r, PASSWORD, 15),
        "randomLocale" => pick(r, LOCALES).to_owned(),
        "randomUserAgent" => pick(r, USER_AGENTS).to_owned(),
        "randomProtocol" => pick(r, &["http", "https"]).to_owned(),
        "randomSemver" => format!("{}.{}.{}", r.below(10), r.below(10), r.below(10)),
        // Names
        "randomFirstName" => pick(r, FIRST).to_owned(),
        "randomLastName" => pick(r, LAST).to_owned(),
        "randomFullName" => format!("{} {}", pick(r, FIRST), pick(r, LAST)),
        "randomNamePrefix" => pick(r, PREFIX).to_owned(),
        "randomNameSuffix" => pick(r, SUFFIX).to_owned(),
        // Profession
        "randomJobArea" => pick(r, JOB_AREA).to_owned(),
        "randomJobDescriptor" => pick(r, JOB_DESCRIPTOR).to_owned(),
        "randomJobTitle" => format!(
            "{} {} {}",
            pick(r, JOB_DESCRIPTOR),
            pick(r, JOB_AREA),
            pick(r, JOB_TYPE)
        ),
        "randomJobType" => pick(r, JOB_TYPE).to_owned(),
        // Phone, address and location (555-01xx numbers are reserved for fiction)
        "randomPhoneNumber" => format!("{}-555-01{}", int(r, 201, 989), digits(r, 2)),
        "randomPhoneNumberExt" => format!(
            "{}-{}-555-01{}",
            int(r, 1, 99),
            int(r, 201, 989),
            digits(r, 2)
        ),
        "randomCity" => pick(r, CITIES).to_owned(),
        "randomStreetName" => format!("{} {}", pick(r, STREETS), pick(r, STREET_KINDS)),
        "randomStreetAddress" => format!(
            "{} {} {}",
            int(r, 1, 9999),
            pick(r, STREETS),
            pick(r, STREET_KINDS)
        ),
        "randomCountry" => pick_t(r, COUNTRIES).0.to_owned(),
        "randomCountryCode" => pick_t(r, COUNTRIES).1.to_owned(),
        "randomLatitude" => format!("{:.4}", (r.below(1_800_001) as f64 / 10_000.0) - 90.0),
        "randomLongitude" => format!("{:.4}", (r.below(3_600_001) as f64 / 10_000.0) - 180.0),
        // Finance
        "randomBankAccount" => digits(r, 8),
        "randomBankAccountName" => pick(r, ACCOUNT_NAMES).to_owned(),
        "randomCreditCardMask" => digits(r, 4),
        "randomBankAccountBic" => format!(
            "{}{}{}",
            chars(r, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ", 4),
            pick_t(r, COUNTRIES).1,
            chars(r, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789", 2)
        ),
        "randomBankAccountIban" => iban(r),
        "randomTransactionType" => pick(r, TRANSACTION_TYPES).to_owned(),
        "randomCurrencyCode" => pick_t(r, CURRENCIES).0.to_owned(),
        "randomCurrencyName" => pick_t(r, CURRENCIES).1.to_owned(),
        "randomCurrencySymbol" => pick_t(r, CURRENCIES).2.to_owned(),
        "randomBitcoin" => {
            let n = int(r, 25, 33) as usize;
            format!("{}{}", pick(r, &["1", "3"]), chars(r, BASE58, n))
        }
        // Business
        "randomCompanyName" => format!("{} {}", pick(r, COMPANY_A), pick(r, COMPANY_B)),
        "randomCompanySuffix" => pick(r, COMPANY_SUFFIX).to_owned(),
        "randomBs" => format!(
            "{} {} {}",
            pick(r, BS_VERB),
            pick(r, BS_ADJECTIVE),
            pick(r, BS_NOUN)
        ),
        "randomBsAdjective" => pick(r, BS_ADJECTIVE).to_owned(),
        "randomBsBuzz" => pick(r, BS_VERB).to_owned(),
        "randomBsNoun" => pick(r, BS_NOUN).to_owned(),
        "randomCatchPhrase" => format!(
            "{} {} {}",
            pick(r, CP_ADJECTIVE),
            pick(r, CP_DESCRIPTOR),
            pick(r, CP_NOUN)
        ),
        "randomCatchPhraseAdjective" => pick(r, CP_ADJECTIVE).to_owned(),
        "randomCatchPhraseDescriptor" => pick(r, CP_DESCRIPTOR).to_owned(),
        "randomCatchPhraseNoun" => pick(r, CP_NOUN).to_owned(),
        // Databases
        "randomDatabaseColumn" => pick(r, DB_COLUMNS).to_owned(),
        "randomDatabaseType" => pick(r, DB_TYPES).to_owned(),
        "randomDatabaseCollation" => pick(r, DB_COLLATIONS).to_owned(),
        "randomDatabaseEngine" => pick(r, DB_ENGINES).to_owned(),
        // Dates (ISO-8601 UTC)
        "randomDateFuture" => date_at(now_ms, 1 + r.below(365 * DAY_MS as u64) as i64),
        "randomDatePast" => date_at(now_ms, -1 - r.below(365 * DAY_MS as u64) as i64),
        "randomDateRecent" => date_at(now_ms, -1 - r.below(DAY_MS as u64) as i64),
        "randomWeekday" => pick(r, WEEKDAYS).to_owned(),
        "randomMonth" => pick(r, MONTHS).to_owned(),
        // Domains, emails and usernames
        "randomDomainName" => format!("{}.example", domain_word(r)),
        "randomDomainSuffix" => pick(r, DOMAIN_SUFFIX).to_owned(),
        "randomDomainWord" => domain_word(r),
        "randomEmail" | "randomExampleEmail" => email(r),
        "randomUserName" => user_name(r),
        "randomUrl" => format!(
            "{}://{}.{}",
            pick(r, &["http", "https"]),
            domain_word(r),
            pick(r, EXAMPLE_DOMAINS)
        ),
        // Files and directories
        "randomFileName" => {
            let (_, ext) = *pick_t(r, OTHER_FILES);
            file_name(r, ext)
        }
        "randomFileType" => pick_t(r, OTHER_FILES)
            .0
            .split('/')
            .next()
            .unwrap_or("application")
            .to_owned(),
        "randomFileExt" => pick_t(r, OTHER_FILES).1.to_owned(),
        "randomCommonFileName" => {
            let (_, ext) = *pick_t(r, COMMON_FILES);
            file_name(r, ext)
        }
        "randomCommonFileType" => pick_t(r, COMMON_FILES)
            .0
            .split('/')
            .next()
            .unwrap_or("application")
            .to_owned(),
        "randomCommonFileExt" => pick_t(r, COMMON_FILES).1.to_owned(),
        "randomFilePath" => {
            let dir = pick(r, DIRECTORIES);
            let (_, ext) = *pick_t(r, COMMON_FILES);
            format!("{dir}/{}", file_name(r, ext))
        }
        "randomDirectoryPath" => pick(r, DIRECTORIES).to_owned(),
        "randomMimeType" => {
            if r.below(2) == 0 {
                pick_t(r, COMMON_FILES).0.to_owned()
            } else {
                pick_t(r, OTHER_FILES).0.to_owned()
            }
        }
        // Stores
        "randomPrice" => format!("{}.{}", int(r, 1, 999), digits(r, 2)),
        "randomProduct" => pick(r, PRODUCTS).to_owned(),
        "randomProductAdjective" => pick(r, PRODUCT_ADJECTIVE).to_owned(),
        "randomProductMaterial" => pick(r, PRODUCT_MATERIAL).to_owned(),
        "randomProductName" => format!(
            "{} {} {}",
            pick(r, PRODUCT_ADJECTIVE),
            pick(r, PRODUCT_MATERIAL),
            pick(r, PRODUCTS)
        ),
        "randomDepartment" => pick(r, DEPARTMENTS).to_owned(),
        // Grammar
        "randomNoun" => pick(r, NOUNS).to_owned(),
        "randomVerb" => pick(r, VERBS).to_owned(),
        "randomIngverb" => pick(r, ING_VERBS).to_owned(),
        "randomAdjective" => pick(r, ADJECTIVES).to_owned(),
        "randomWord" => match r.below(3) {
            0 => pick(r, NOUNS),
            1 => pick(r, VERBS),
            _ => pick(r, ADJECTIVES),
        }
        .to_owned(),
        "randomWords" => {
            let n = int(r, 2, 5);
            (0..n).map(|_| pick(r, NOUNS)).collect::<Vec<_>>().join(" ")
        }
        "randomPhrase" => format!(
            "If we {} the {}, we can get to the {} {} through the {} {}!",
            pick(r, VERBS),
            pick(r, NOUNS),
            pick(r, ADJECTIVES),
            pick(r, NOUNS),
            pick(r, ADJECTIVES),
            pick(r, NOUNS)
        ),
        // Lorem ipsum
        "randomLoremWord" => pick(r, LOREM).to_owned(),
        "randomLoremWords" => lorem_words(r, 3),
        "randomLoremSentence" => lorem_sentence(r),
        "randomLoremSentences" => lorem_sentences(r, 2, 6),
        "randomLoremParagraph" => lorem_paragraph(r),
        "randomLoremParagraphs" => (0..3)
            .map(|_| lorem_paragraph(r))
            .collect::<Vec<_>>()
            .join("\n"),
        "randomLoremText" => lorem_sentences(r, 2, 4),
        "randomLoremSlug" => lorem_words(r, 3).replace(' ', "-"),
        "randomLoremLines" => {
            let n = int(r, 1, 5);
            (0..n)
                .map(|_| lorem_sentence(r))
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_709_210_096_789; // 2024-02-29T12:34:56.789Z

    fn gen_seeded(name: &str, seed: u64) -> String {
        let out = generate(name, &mut SplitMix(seed), NOW);
        out.unwrap_or_else(|| panic!("{name} is not generated"))
    }

    #[test]
    fn every_listed_name_generates() {
        for name in NAMES {
            if matches!(
                *name,
                "guid" | "randomUUID" | "timestamp" | "isoTimestamp" | "runId"
            ) {
                continue;
            }
            for seed in 0..20 {
                let v = gen_seeded(name, seed);
                assert!(!v.is_empty(), "{name} empty");
            }
        }
        assert!(generate("randomNope", &mut SplitMix(1), NOW).is_none());
    }

    #[test]
    fn same_seed_same_value() {
        for name in NAMES
            .iter()
            .filter(|n| n.starts_with("random") && **n != "randomUUID")
        {
            assert_eq!(gen_seeded(name, 42), gen_seeded(name, 42), "{name}");
        }
        let a: Vec<String> = (0..10).map(|s| gen_seeded("randomFullName", s)).collect();
        let distinct: std::collections::HashSet<_> = a.iter().collect();
        assert!(distinct.len() > 3, "{a:?}");
    }

    #[test]
    fn shapes() {
        for seed in 0..200 {
            let ip = gen_seeded("randomIP", seed);
            assert!(ip.parse::<std::net::Ipv4Addr>().is_ok(), "{ip}");
            let ip6 = gen_seeded("randomIPV6", seed);
            assert!(ip6.parse::<std::net::Ipv6Addr>().is_ok(), "{ip6}");
            let mac = gen_seeded("randomMACAddress", seed);
            assert_eq!(mac.len(), 17, "{mac}");
            let hex = gen_seeded("randomHexColor", seed);
            assert!(hex.starts_with('#') && hex.len() == 7, "{hex}");
            let email = gen_seeded("randomEmail", seed);
            assert!(
                email.contains('@') && email.contains("@example."),
                "{email}"
            );
            let n: u32 = gen_seeded("randomInt", seed).parse().unwrap();
            assert!(n <= 1000);
            let lat: f64 = gen_seeded("randomLatitude", seed).parse().unwrap();
            assert!((-90.0..=90.0).contains(&lat));
            let lon: f64 = gen_seeded("randomLongitude", seed).parse().unwrap();
            assert!((-180.0..=180.0).contains(&lon));
            let card = gen_seeded("randomCreditCardMask", seed);
            assert!(card.len() == 4 && card.bytes().all(|b| b.is_ascii_digit()));
            let price: f64 = gen_seeded("randomPrice", seed).parse().unwrap();
            assert!(price >= 1.0 && price < 1000.0);
            let semver = gen_seeded("randomSemver", seed);
            assert_eq!(semver.split('.').count(), 3);
            let phone = gen_seeded("randomPhoneNumber", seed);
            assert_eq!(phone.len(), 12, "{phone}");
            assert!(["true", "false"].contains(&gen_seeded("randomBoolean", seed).as_str()));
            let slug = gen_seeded("randomLoremSlug", seed);
            assert_eq!(slug.split('-').count(), 3, "{slug}");
            assert!(gen_seeded("randomLoremSentence", seed).ends_with('.'));
            let bic = gen_seeded("randomBankAccountBic", seed);
            assert_eq!(bic.len(), 8, "{bic}");
            assert!(gen_seeded("randomUrl", seed).starts_with("http"));
            assert!(gen_seeded("randomFilePath", seed).starts_with('/'));
            assert!(gen_seeded("randomMimeType", seed).contains('/'));
        }
    }

    #[test]
    fn iban_checksum_is_valid() {
        for seed in 0..100 {
            let iban = gen_seeded("randomBankAccountIban", seed);
            assert_eq!(iban.len(), 22, "{iban}");
            // ISO 13616: move the first four characters to the end, letters to numbers.
            let moved = format!("{}{}", &iban[4..], &iban[..4]);
            let numeric: String = moved
                .chars()
                .map(|c| {
                    if c.is_ascii_digit() {
                        c.to_string()
                    } else {
                        (c as u32 - 'A' as u32 + 10).to_string()
                    }
                })
                .collect();
            let rem = numeric
                .bytes()
                .fold(0u32, |acc, b| (acc * 10 + u32::from(b - b'0')) % 97);
            assert_eq!(rem, 1, "{iban}");
        }
    }

    #[test]
    fn dates_are_relative_to_now() {
        for seed in 0..50 {
            let future = gen_seeded("randomDateFuture", seed);
            let past = gen_seeded("randomDatePast", seed);
            let recent = gen_seeded("randomDateRecent", seed);
            let now = super::super::iso8601(NOW);
            assert!(future > now, "{future}");
            assert!(past < now, "{past}");
            assert!(
                recent < now && recent.as_str() >= "2024-02-28T12:34",
                "{recent}"
            );
        }
    }
}
