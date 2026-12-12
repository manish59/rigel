# Data platforms at the top 25 pharma companies, and where Rigel can validate them

Research date: 2026-12-12. Evidence: public job postings (2024 to 2026). The research was done
with an AI agent using web search; read the limitations at the end before quoting a number.

## Summary

1. All 25 companies had public data-engineering postings, and 24 of them name at least one GxP
   term (GxP, CSV, CSA, 21 CFR Part 11, Annex 11, GAMP 5). The exception is Merck & Co. (MSD),
   where none was found (probably a search gap).
2. The data stack is the same almost everywhere: **Databricks (23 of 25), Snowflake (22) and
   AWS (22)**, with Azure as the second cloud (13).
3. These three platforms already have worked examples in Rigel's `validation_guide`, so **Rigel
   can address the core warehouse and lakehouse layer at 24 of the 25 companies today**
   (Viatris is the exception: Azure, Fabric and SAP).
4. The gaps sit next to that layer: Microsoft Entra ID auth for the Azure data services
   (13 companies), pipelines and orchestration (dbt and Airflow, 12), manufacturing and OT data
   (AVEVA PI, MES, LIMS, Kafka, MQTT: about 10), BI reports (Power BI, Tableau, Spotfire: 9) and
   Google BigQuery (3 named, about 8 with any GCP mention).
5. Of the 34 platforms seen, 7 are class A (ready today), 14 B (works, no example),
   10 C (partial or uncertain) and 3 D (not testable).
6. Top additions, in order: Entra ID OAuth with Azure examples; dbt and Airflow pipeline
   examples; an OT and manufacturing pack (PI Web API, Kafka, MQTT); BI report reconciliation
   (Power BI, Tableau); Google service-account auth with BigQuery.
7. Job posts are indirect evidence: they show which skills are wanted, not which systems are
   validated or how many there are.

## Method and sources

**Ranking.** FY2025 revenue from IntuitionLabs, *Top pharmaceutical companies by revenue*, which
links each figure to the company's annual report or SEC filing:
<https://intuitionlabs.ai/articles/top-pharmaceutical-companies-by-revenue> (top 20
calendar-year filers).

- Cross-checks: BioSpace for the top 5
  (<https://www.biospace.com/business/j-j-reigns-as-top-pharma-by-revenue-while-lilly-leapfrogs-on-strong-obesity-sales>);
  GxP News summarising Fierce Pharma's *Top 20 pharma companies by 2025 revenue*
  (<https://gxpnews.net/en/2026/05/the-luckiest-top-20-global-pharma-companies-by-revenue/>).
- Fierce Pharma itself returned HTTP 403 and was not read directly.
- Ranks 21 to 25 and non-December fiscal years: Takeda (FY to March, about $30B), Merck KGaA
  (group about EUR 21B), CSL ($15.4B), Astellas ($13.8B), Daiichi Sankyo ($13.7B).
- The order around ranks 15 to 25 depends on the source (pharma-only vs consolidated revenue,
  fiscal years, exchange rates).

| Rank | Companies |
| --- | --- |
| 1-5 | J&J, Roche, Eli Lilly, Merck & Co., Pfizer |
| 6-10 | AbbVie, AstraZeneca, Novartis, Bayer, Sanofi |
| 11-15 | BMS, Novo Nordisk, GSK, Amgen, Boehringer Ingelheim |
| 16-20 | Takeda, Gilead, Merck KGaA, Teva, CSL |
| 21-25 | Regeneron, Viatris, Astellas, Daiichi Sankyo, Vertex |

**Postings.** About 45 web searches: one per company (data engineer plus Databricks, Snowflake,
AWS or Azure plus GxP), then cross-company searches for other tools (Palantir, PI and MES, LIMS,
BI, Informatica and Collibra, Kafka and SAP, Fabric and Synapse, Veeva). Sources: company careers
sites and aggregators (Built In, Dice, Teal, 4dayweek, foundit, Bayt, WeAreDevelopers,
arbeitsagentur.de, xtalks). Evidence comes from search-result text and listing summaries; most
postings were not opened in full. No personal data recorded; no logins, forms or contact.

## Per-company table

DBX = Databricks, SF = Snowflake, P11 = 21 CFR Part 11.

| # | Company | Platforms found | GxP terms seen | Evidence (representative) |
| --- | --- | --- | --- | --- |
| 1 | Johnson & Johnson | DBX, SF, AWS (S3, Redshift), Azure (ADF, Synapse), Airflow, dbt, StreamSets, Tableau, Power BI, Spotfire, PI Vision | GxP, CSV | [Staff Data Engineer](https://www.careers.jnj.com/en/jobs/r-096100/staff-data-engineer/); [Lead Data Platform Eng.](https://www.careers.jnj.com/en/jobs/r-068271/lead-data-platform-engineer/); [Data Eng., Tech Services](https://www.careers.jnj.com/en/jobs/r-091172/data-engineer-technology-services/); [Mgr FDE Data & Intelligence](https://www.careers.jnj.com/en/jobs/r-090548/mgr-forward-deployed-engineer-data-intelligence/); [Sr Eng. Analytics](https://www.careers.jnj.com/en/jobs/r-113300/senior-engineer-analytics-productivity-solutions/) |
| 2 | Roche (incl. Genentech) | DBX, SF, AWS (Glue), dbt, PostgreSQL, Oracle, AVEVA PI, MQTT | GxP, P11, IQ/OQ/PQ | [Genentech DE](https://www.builtinnyc.com/job/data-engineer/7669995); [Sr DE](https://builtin.com/job/senior-data-engineer/7668621); [IT OT D&A Eng.](https://builtin.com/job/it-ot-data-analytics-engineer/7668602); [Genentech PI/MQTT/UNS](https://careers.ncbiotech.org/companies/genentech/jobs/87387031-data-senior-data-analytics-engineer-pi-mqtt-and-uns) |
| 3 | Eli Lilly | DBX (Unity Catalog), SF, AWS (Glue, EMR, Redshift, Lambda), Azure, GCP (option), Kafka, MQTT, MES, LIMS (LabWare, LabVantage), Power BI, Tableau, Veeva, Seeq | GxP, GMP, CSV, data integrity | [DE Lilly Medicine Foundry](https://www.dice.com/job-detail/f5597a7e-e903-4805-aa85-42f33b58ba12); [Data Engineer](https://www.tealhq.com/job/data-engineer_7ea1ad1b3142e55e9a1b87104ce472cf678db); [Databricks Data Architect](https://builtin.com/job/ai-ml-senior-engineer/7451426); [Sr Principal Eng. - Data](https://wellfound.com/jobs/4952125-sr-principal-engineer-data); [Informatics Eng.](https://www.dice.com/job-detail/35c6cabf-bc8e-46f2-89eb-a4879d30220d) |
| 4 | Merck & Co. (MSD) | DBX, SF, AWS (Glue, Redshift), Azure, dbt, Airflow, Terraform | none found | [Sr Spec. GSF DnA DE](https://4dayweek.io/job/senior-specialist-gsf-dna-data-engineer-at-merck-416fd3e8); [Spec. DE](https://www.foundit.in/job/specialist-data-engineering-msd-hyderabad-secunderabad-telangana-53093902); [Sr Spec. DE](https://builtin.com/job/senior-specialist-data-engineering-multiple-openings/2713921); [Sr Databricks Platform Eng.](https://www.dice.com/job-detail/09959918-0c19-48e8-ae6e-35c1ea21ed8f) |
| 5 | Pfizer | SF, DBX, AWS (IAM), Azure Synapse, BigQuery (option), Kafka, Airflow, MQTT, AVEVA PI, MES, SAP S/4HANA, Informatica, Oracle, Tableau, Power BI | GxP, SOX | [Sr Snowflake Platform Eng.](https://www.pfizer.com/about/careers/job/4959284); [DE Databricks](https://pfizer.com/about/careers/job/4924036); [Head Data & BI Platform Eng.](https://www.builtinnyc.com/job/head-data-bi-platform-engineering/10263272); [OT & Mfg Data Architect](https://www.pfizer.com/about/careers/job/4968537); [Sr Mgr AI & Analytics DE](https://www.pfizer.com/about/careers/job/4947753) |
| 6 | AbbVie | SF, DBX, AWS (Lambda, Step Functions, EventBridge), Azure, GCP (option), dbt, Airflow, OSIsoft PI, LIMS, Informatica, Power BI, Spotfire | GxP, P11, data integrity | [DE PDS&T CMC](https://careers.abbvie.com/en/job/data-engineer-pds-and-t-cmc-in-north-chicago-il-jid-31634); [Sr DE](https://careers.abbvie.com/en/job/senior-data-engineer-hybrid-in-mettawa-il-jid-15102); [Engineer, Tech I](https://careers.abbvie.com/en/job/engineer-technology-i-in-mettawa-il-jid-30585); [Lead D&A Eng.](https://illinoisjoblink.illinois.gov/jobs/11990862) |
| 7 | AstraZeneca (incl. Alexion) | SF (Snowpark, Iceberg), DBX, AWS (S3, Redshift, Glue), dbt, Fivetran, Airflow | GxP, SOX | [Director Ent. DE Lead](https://www.foundit.in/job/director-enterprise-data-engineering-lead-astrazeneca-chennai-60476259); [Consultant DE](https://www.foundit.in/job/consultant-data-engineer-astrazeneca-chennai-55663991); [DE - Snowflake UK](https://work180.com/en-gb/for-women/employer/astrazeneca-uk/job/481216/data-engineer---snowflake); [Alexion DE](https://careers.alexion.com/job/barcelona/data-engineer/43991/81780667648) |
| 8 | Novartis | DBX, SF, AWS (S3, Glue, Redshift), Palantir Foundry (data42) | GxP (GLP/GCP) | [REQ-10093347](https://www.novartis.com/careers/career-search/job/details/req-10093347-data-engineer); [REQ-10087165](https://www.novartis.com/careers/career-search/job/details/req-10087165-senior-data-engineer-data-ai-platforms); [REQ-10019240](https://novartis.com/careers/career-search/job/details/req-10019240-data-engineer); [REQ-10080309 Foundry](https://www.novartis.com/careers/career-search/job/details/req-10080309-snr-specialist-data-engineering-expert-palantir-foundry) |
| 9 | Bayer | DBX (Unity Catalog, Asset Bundles), SF, AWS (Redshift, SageMaker), Google Cloud | GxP, CSV | [DE Bengaluru](https://www.foundit.in/job/data-engineer-bayer-bengaluru-bangalore-70084776); [DE GCP/AWS GxP](https://www.dice.com/job-detail/0f4179df-be65-44c5-aa3d-5bada35372af); [Lead DE Warsaw](https://justjoin.it/job-offer/bayer-sp-z-o-o-lead-data-engineer) |
| 10 | Sanofi | SF, AWS, DBX, Informatica IICS, Talend, dbt, Airflow, OSIsoft/AVEVA PI | GxP, SOX (as plus) | [DE Paris](https://jobs.sanofi.com/en/job/paris/data-engineer/2649/22352619328); [Lead DE Cambridge](https://jobs.sanofi.com/en/job/cambridge/lead-data-engineer/2649/12378144768); [DE Expert India](https://jobs.sanofi.com/en/job/india/data-engineer-expert/2649/24340424768); [OSI PI Eng. III](https://themuse.com/jobs/sanofius/data-historian-osi-pi-engineer-iii) |
| 11 | BMS | AWS (S3, Glue, Redshift, Athena, Lambda, Kinesis, SQS, SNS, Step Functions), DBX, SF/BigQuery (options), Informatica, Spotfire, Tableau | GxP, GMP, IEC 62304 | [DE Hyderabad](https://www.bayt.com/en/india/jobs/data-engineer-74889645/); [DE Clinical Ops](https://xtalks.com/job/data-engineer-clinical-operations/); [Sr DE](https://builtin.com/job/senior-data-engineer/8749797); [Director DE & Analytics](https://builtin.com/job/director-data-engineering-analytics/9656903) |
| 12 | Novo Nordisk | Azure Databricks, SF, AWS, Azure, Informatica, dbt | GxP, P11 | [Lead DE 349618](https://www.novonordisk.com/careers/find-a-job/job-ad.349618.en_GB.html); [Principal DE 347377](https://www.novonordisk.com/careers/find-a-job/job-ad.347377.en_GB.html); [Sr DE 347442](https://www.novonordisk.com/careers/find-a-job/job-ad.347442.en_GB.html); [Sr DE 339580](https://www.novonordisk.com/careers/find-a-job/job-ad.339580.en_GB.html) |
| 13 | GSK | Google Cloud (BigQuery, GCS), Azure (ADF), DBX, Airflow, dbt, Kafka | GxP, validation, change control | [DE GCP/BigQuery](https://www.experis.co.uk/job/data-engineer-gsk0jp00107167); [Sr DE UK](https://builtinlondon.uk/job/senior-data-engineer/12367759); [Sr Data Platform Eng.](https://www.wearedevelopers.com/en/jobs/ext/6732993/senior-data-platform-engineer) |
| 14 | Amgen | DBX, AWS, SF, Redshift, PI historian, MES, Veeva Vault, MuleSoft, Power BI, Tableau, Spotfire, Collibra/Alation | GxP, audit trails | [Data Engineer](https://careers.amgen.com/en/job/hyderabad/data-engineer/87/92320479952); [Principal DE](https://careers.amgen.com/en/job/hyderabad/principal-data-engineer/87/82468198416); [DE Veeva Vault](https://careers.amgen.com/en/job/hyderabad/data-engineer-veeva-vault/87/83100200304); [Data Historian Eng.](https://careers.amgen.com/en/job/hyderabad/manufacturing-systems-engineer-data-historian/87/87896829456) |
| 15 | Boehringer Ingelheim | AWS (S3, Glue, Lambda, Kinesis), SF, DBX, dbt, Kafka, Airflow, SAP BW, MES | GxP, GMP | [Sr DE Ingelheim](https://www.arbeitsagentur.de/jobsuche/jobdetail/20177-44465110-924-S); [Assoc/Sr DE Biberach](https://jobs.boehringer-ingelheim.com/job/Biberach-Associate-Senior-Data-Engineer-Germ/1287975001); [DE Sant Cugat](https://jobs.boehringer-ingelheim.com/job/Sant-Cugat-del-Vall%C3%A8s-Data-Engineer-Spai/1390410033/); [Sr MES DE](https://www.wearedevelopers.com/en/jobs/ext/5630700/senior-mes-data-engineer-kafka-aws-hybrid) |
| 16 | Takeda | DBX, AWS (S3, Glue, Lambda, IAM), SF, Redshift, Informatica, Power BI | GxP, CSV, GAMP 5, P11, ALCOA+ | [Principal DE](https://jobs.takeda.com/job/bengaluru/principal-data-engineer/1113/100299297440); [Principal DE - Databricks](https://jobs.takeda.com/job/bengaluru/principal-data-engineer-databricks/1113/78293839584); [DE Professional II](https://jobs.takeda.com/job/bengaluru/data-engineering-professional-ii/1113/98385002336); [AD Clinical DE](https://jobs.takeda.com/job/boston/associate-director-clinical-data-engineer-cde/1113/89806974720) |
| 17 | Gilead | AWS (Bedrock), DBX, SF/Redshift (secondary) | GxP, P11, EU Annex 11 | [Commercial DE](https://www.choppingblock.ai/jobs/commercial-data-engineer-at-gilead-sciences); [AI Eng.](https://www.wearedevelopers.com/en/jobs/ext/6368216/ai-engineer-aws-bedrock-claude-databricks); [DE India](https://www.bayt.com/en/india/jobs/data-engineer-75529587/) |
| 18 | Merck KGaA | Palantir Foundry, SF, AWS, Tableau | validated state, GxP-equivalent | [(Sr) Software Eng.](https://www.arbeitsagentur.de/jobsuche/jobdetail/12649-1623292-1-S); [Sr DE](https://www.arbeitsagentur.de/jobsuche/jobdetail/12649-1646474-1-S); [Lead Architect Snowflake](https://www.arbeitsagentur.de/jobsuche/jobdetail/12649-1623294-2-S) |
| 19 | Teva | Azure (ADF, Azure ML), DBX, SF | GxP | [DE III](https://careers.teva/job/Bangalore-Data-Engineer-III-Indi-560052/1173988500); [DE Sofia](https://careers.teva/job/Sofia-Data-Engineer-Bulg-1407/1244395000); [Sr Dir IT](https://careers.teva/job/Sofia-Sr-Dir-IT-Business-Application-Bulg-1407/1361090200) |
| 20 | CSL | SF, DBX, AWS (Redshift), Azure, GCP | GxP | [DE & Architect](https://aijobs.net/job/1045507-data-engineer-architect); [Sr D&A Lead Bern](https://www.jobs.ch/en/vacancies/detail/98bd7afe-9346-464f-8236-7a3aa238f5c9/); [R&D Data Stewardship](https://jobs.csl.com/en/jobs/senior-manager-r-d-data-stewardship-en-r-278467) |
| 21 | Regeneron | AWS, Azure, SF, DBX | GxP, P11, CSA | [Principal DE](https://careers.regeneron.com/ja/仕事/r43097/principal-data-engineer/); [Sr Staff Eng.](https://careers.regeneron.com/ja/仕事/r47989/sr-staff-engineer-data-management-dea/); [Sr Mgr AI DE](https://builtin.com/job/senior-manager-artificial-intelligence-data-engineer/9592324) |
| 22 | Viatris | Azure Data Lake, Microsoft Fabric, Power BI, SAP S/4HANA/MDG | GxP | [Omnichannel DE](https://www.workingnomads.com/jobs/omnichannel-data-engineer-viatris); [Quality Master Data](https://www.workingnomads.com/jobs/global-quality-master-data-specialist-viatris); [BA MDM](https://builtin.com/job/business-analyst-master-data-management/9341362) |
| 23 | Astellas | DBX, AWS (Redshift, S3), Azure, Qlik, Tableau, Power BI, Talend | GxP SLC | [DE Mexico](https://careers.astellas.com/job/Ciudad-de-Mexico-Data-Engineer-Ciud-01210/1343255700); [Clinical DE](https://builtin.com/job/clinical-data-engineer-rdx-dq/7880309); [Databricks DE](https://builtin.com/job/databricks-data-engineer/7880238); [BI & DWH DE](https://builtin.com/job/bi-data-warehouse-data-engineer/7880300) |
| 24 | Daiichi Sankyo | SF, dbt, Airflow, DBX, AWS (plus) | GxP, P11 | [DE Munich](https://jobs.daiichi-sankyo.eu/job/Munich-Data-Engineer-%28mfx%29-81379/1111807901); [Sr Data Platform Eng.](https://jobs.daiichi-sankyo.eu/job/Munich-Senior-Data-Platform-Engineer-%28mfx%29-81379/1049584401/); [AD DE](https://www.biospace.com/job/2748835/associate-director-data-engineering-data-architecture/) |
| 25 | Vertex | DBX, SF, AWS, Redshift, Airflow, MES, LIMS | GxP, system validation | [Principal DE Research](https://builtin.com/job/data-engineering-principal-research-data-engineer/8674893); [Principal DE Mfg](https://jobs.recruiter.com/jobs/14673390306-principal-data-engineer-manufacturing-supply-chain); [Dir. Data Gov.](https://builtin.com/job/director-data-governance-engineering-research/7886771) |

## Platform frequency

Companies with at least one posting that names the platform (a platform listed only as an
option, "A, B or C", still counts).

| Platform | # | Companies |
| --- | --- | --- |
| Databricks | 23 | all except Merck KGaA, Viatris |
| Snowflake | 22 | all except GSK, Viatris, Astellas |
| AWS (any) | 22 | all except GSK, Teva, Viatris |
| Azure (any data service) | 13 | J&J, Lilly, Merck, Pfizer, AbbVie, Sanofi, Novo, GSK, Teva, CSL, Regeneron, Viatris, Astellas |
| AWS Redshift | 12 | J&J, Lilly, Merck, Novartis, AZ, Bayer, BMS, Takeda, CSL, Astellas, Vertex, Gilead |
| dbt | 10 | J&J, Roche, Merck, AbbVie, AZ, Novo, GSK, BI, Daiichi, Sanofi |
| Airflow | 10 | J&J, Merck, AbbVie, AZ, GSK, Sanofi, Daiichi, Vertex, Pfizer, BI |
| AWS Glue | 8 | Roche, Lilly, Merck, Novartis, AZ, BMS, BI, Takeda |
| Google Cloud (any) | 8 | GSK, Pfizer, BMS, Bayer, CSL, Lilly, AbbVie, Sanofi |
| AWS S3 | 7 | J&J, Novartis, AZ, BMS, BI, Takeda, Astellas |
| Power BI | 7 | J&J, Lilly, Pfizer, AbbVie, Amgen, Astellas, Viatris |
| Tableau | 7 | J&J, Lilly, Pfizer, BMS, Amgen, Astellas, Merck KGaA |
| Informatica | 6 | Pfizer, AbbVie, Sanofi, BMS, Novo, Takeda |
| OSIsoft/AVEVA PI | 6 | Pfizer, Amgen, Sanofi, AbbVie, Roche, J&J |
| Lambda/Step Functions | 6 | Lilly, AbbVie, BMS, BI, Takeda, Daiichi |
| MES | 5 | Lilly, Pfizer, Amgen, BI, Vertex |
| Kafka | 4 | Pfizer, Lilly, BI, GSK |
| Spotfire | 4 | J&J, AbbVie, BMS, Amgen |
| ADF | 3 | J&J, GSK, Teva |
| BigQuery | 3 | GSK, Pfizer, BMS |
| MQTT | 3 | Pfizer, Lilly, Roche |
| LIMS | 3 | Lilly, AbbVie, Vertex |
| SAP | 3 | Pfizer, BI, Viatris |
| Palantir Foundry | 2 | Novartis, Merck KGaA |
| Oracle | 2 | Roche, Pfizer |
| Synapse | 2 | J&J, Pfizer |
| Talend | 2 | Sanofi, Astellas |
| Veeva Vault | 2 | Amgen, Lilly |
| Kinesis | 2 | BMS, BI |
| Fabric/ADLS, Athena, EMR, SQS/SNS, SageMaker, Fivetran, Qlik, Collibra/Alation, PostgreSQL | 1 each | Viatris; BMS; Lilly; BMS; Bayer; AZ; Astellas; Amgen; Roche |
| Teradata, Hadoop, SAS, Domo, Dataiku, Denodo, STARLIMS | 0 | searched, not found |

**GxP terms.** GxP at 24 companies (all but Merck & Co.). 21 CFR Part 11: Roche, Lilly, AbbVie,
Novo, Takeda, Gilead, Regeneron, Daiichi. CSV: J&J, Lilly, Bayer, Takeda. CSA: Regeneron.
GAMP 5 and ALCOA+: Takeda. EU Annex 11: Gilead. IQ/OQ/PQ: Genentech.

## Rigel coverage today

- **A**: ready today, with a worked example in `validation_guide`.
- **B**: works today through a native connection or REST API, no example.
- **C**: partial or uncertain.
- **D**: not testable today.

| Platform | Class | Why | Cos |
| --- | --- | --- | --- |
| Databricks | A | Worked example: SQL Statement Execution, Jobs and Unity Catalog REST with a bearer token; local stand-in in `testenv/databricks-sim`. Azure shops that require Entra tokens instead of PATs fall to C. | 23 |
| Snowflake | A | Worked example uses the SQL API. Uncertain: key-pair JWT (RS256 plus fingerprint claims) through Rigel's JWT auth; OAuth tokens should work. | 22 |
| AWS S3 | A | Native connection plus a SigV4 example. | 7 |
| AWS Redshift | A | Redshift Data API over SigV4 (worked example). The Postgres wire protocol is untested. | 12 |
| AWS Glue | A | Worked example. | 8 |
| AWS Athena | A | Worked example. | 1 |
| PostgreSQL | A | Native connection with a worked example. | 1 |
| Lambda/Step Functions/Kinesis/EMR/SageMaker | B | SigV4 JSON APIs, no examples. | 8 |
| SQS/SNS | B | Native connections. | 1 |
| Azure SQL/SQL Server | B | mssql connection, SQL auth only. Entra-only databases are C. | - |
| GCS | B | S3-compatible API with HMAC keys. | (8) |
| Palantir Foundry | B | REST with a bearer token. Not tried. | 2 |
| Informatica IDMC | B | REST login then a session header, as a two-step chain. | 6 |
| Talend Cloud | B | Bearer REST. | 2 |
| Collibra/Alation | B | REST APIs. | 1 |
| dbt | B | dbt Cloud API. Core outputs can be checked in the warehouse. | 10 |
| Airflow | B | Stable REST API. MWAA token exchange is uncertain. | 10 |
| Fivetran | B | Basic-auth REST. | 1 |
| Kafka | B | Native connection. MSK IAM and some SASL setups are uncertain. | 4 |
| MQTT | B | Native connection. | 3 |
| Veeva Vault | B | Auth call returns a session id, then VQL REST. | 2 |
| Azure Data Factory | C | ARM REST needs an Entra token. Client-credentials via generic OAuth2 is untested; certificate and managed identity are not supported. | 3 |
| Synapse/Fabric | C | REST needs Entra. SQL endpoints need Entra auth on TDS. | 2 |
| ADLS Gen2 | C | Entra or SAS. Not S3-compatible. | 1 |
| BigQuery | C | Needs a Google OAuth token. Service-account JWT-bearer support is unconfirmed. | 3 |
| SAP BW/HANA/S4 | C | Only through exposed OData services. No HANA driver. | 3 |
| Power BI | C | `executeQueries` needs Entra. Visuals cannot be checked. | 7 |
| Tableau | C | REST PAT sign-in then view data as CSV is plausible. Dashboards cannot be checked. | 7 |
| Qlik | C | Cloud REST is plausible. On-prem Engine (WebSocket, certificates) is uncertain. | 1 |
| LIMS | C | Only if the vendor REST module is enabled. | 3 |
| AVEVA PI | C | PI Web API with Basic works. Kerberos-only sites are not supported. | 6 |
| Oracle | D | No driver; ORDS is rare in GxP systems. | 2 |
| Spotfire | D | Thick client; the server API does not expose analysis data. | 4 |
| MES | D | Vendor-specific with no public API. Indirectly testable through Kafka/MQTT feeds (C at best). | 5 |
| (not seen) Teradata/Hadoop | D | JDBC only. | 0 |
| (not seen) Dataiku/Domo/Denodo/SAS Viya | B/C | REST APIs exist. | 0 |

**Counts over the 34 platforms seen: A = 7, B = 14, C = 10, D = 3.**

What this means for selling: Rigel already has class-A examples for the main platform at 24 of
the 25 companies (Viatris is the exception). The objections a buyer is likely to raise are
elsewhere: "our Databricks is Azure and uses Entra"; "we need to validate the dbt/Airflow
pipeline and the Power BI report, not just the table"; "manufacturing data comes from PI and
MES".

## Top 5 recommendations

| # | Addition | Covers | Effort |
| --- | --- | --- | --- |
| 1 | **Entra ID auth and an Azure pack.** Client-credentials with a secret and with a certificate, plus a token for TDS. Examples: Azure Databricks with Entra, ADF runs, Synapse/Fabric SQL, ADLS. | 13; also unblocks Azure Databricks and Power BI | M |
| 2 | **dbt and Airflow pipeline validation.** DAG and job runs, dbt `run_results`/`manifest`, source-to-target row reconciliation, mapped to OQ/PQ. | 12 | S |
| 3 | **OT and manufacturing pack.** PI Web API, Kafka and MQTT batch-event checks with ALCOA+ fields; MES-to-lakehouse reconciliation. | about 10 | M (L with Kerberos) |
| 4 | **BI report reconciliation.** Power BI `executeQueries` and Tableau REST view data compared with the warehouse query. | 9 | M |
| 5 | **Google service-account JWT and a BigQuery/GCS example.** | 3 named, 8 with any GCP | S-M |

Smaller additions: Informatica IDMC example (S, 6 companies); AWS Lambda, Step Functions and
Kinesis examples (S, about 8); Veeva Vault VQL example (S); native Oracle driver (L); verify
Snowflake key-pair JWT (S).

## Limitations

- **Job posts are indirect evidence.** They show skills a team wants, sometimes as an option
  list. They do not show production use, scale, which systems are GxP-validated, or who buys
  validation tooling.
- **Shallow, keyword-led search.** About 45 searches; most evidence is search-result text and
  aggregator summaries, not full postings. The first queries named Databricks, Snowflake and
  AWS, which biases counts towards those three. BI, OT, LIMS, SAP and Veeva are probably
  undercounted; zero hits do not mean a platform is absent.
- **Attribution.** Listings that did not clearly name the employer were excluded.
- **Dates.** Postings range from 2023 to November 2026; many are closed, and links may break.
- **Subsidiaries.** Genentech under Roche, Alexion under AstraZeneca; CSL Behring, Seqirus and
  Vifor under CSL.
- **Not verified.** The ranking for positions 15 to 25 (Fierce Pharma was not readable).
  Whether Rigel's OAuth2/JWT handles Entra certificate assertions, Google service-account JWT or
  Snowflake key-pair JWT. No Rigel runs were made against these platforms.
- **Merck & Co.** No GxP term surfaced; more likely a search gap than evidence of none.
