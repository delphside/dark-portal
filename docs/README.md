# Dark Portal docs

This folder holds Dark Portal's documents, numbered `5.x.y` in its range
([2.1](https://github.com/delphside/programme/blob/main/records/2.1-applications.md))
of the programme-wide numbering
([1.5](https://github.com/delphside/programme/blob/main/docs/1.5-writing-documents.md#each-range-covers-one-scope)).

## I need to

Each task links to the section that covers it:

| I need to | Read |
| --- | --- |
| find out why a job failed | [5.3.2 *When a job fails*](5.3.2-operating.md#when-a-job-fails) |
| read a `dp-run` exit status | [5.3.2 *`dp-run`'s exit statuses*](5.3.2-operating.md#dp-runs-exit-statuses) |
| run an ad hoc session | [5.3.2 *An ad hoc session*](5.3.2-operating.md#an-ad-hoc-session) |
| build, release or deploy | [5.3.3 *What to type*](5.3.3-building-releasing-and-deploying.md#what-to-type) |
| read what a Turpin exit means | [5.3.3 *What each exit means*](5.3.3-building-releasing-and-deploying.md#what-each-exit-means) |
| recover a failed first deploy | [5.3.3 *After a failed first deploy*](5.3.3-building-releasing-and-deploying.md#after-a-failed-first-deploy) |
| roll back | [5.3.3 *What to type*](5.3.3-building-releasing-and-deploying.md#what-to-type), and [5.3.7 *What a rollback can undo*](5.3.7-how-building-releasing-and-deploying-work.md#what-a-rollback-can-undo) |
| import recipes or set an input | [5.3.2 *Import recipes or set an input*](5.3.2-operating.md#import-recipes-or-set-an-input) |
| look up a setting | [5.4.1 Configuration](5.4.1-configuration.md) |

## 5.1 Overview

These documents say what Dark Portal is, what its parts are and what it is
made with:

| Document | Covers |
| --- | --- |
| [5.1.0 Requirements](5.1.0-requirements.md) | what Dark Portal must do, numbered |
| [5.1.1 Architecture](5.1.1-architecture.md) | the auction house as the data shows it, its parts, the data layers, where they run, the hourly run, and restarts and recovery |
| [5.1.3 Technology decisions](5.1.3-technology-decisions.md) | what it is built with, and why |

## 5.2 Functional design

These documents say what Dark Portal does with the data:

| Document | Covers |
| --- | --- |
| [5.2.1 Collection](5.2.1-collection.md) | fetching snapshots and item data into bronze ([5.1.1 *Data layers*](5.1.1-architecture.md#data-layers)) |
| [5.2.2 Listing lifecycle and events](5.2.2-listing-lifecycle-and-events.md) | turning snapshots into events |
| [5.2.3 Consumable profiles](5.2.3-consumable-profiles.md) | what a commodity's profile shows |
| [5.2.4 Opportunity screen](5.2.4-opportunity-screen.md) | commodities below their usual price, and listings below the vendor price |
| [5.2.5 Changes in Blizzard's responses](5.2.5-changes-in-blizzards-responses.md) | what `dp` tolerates when Blizzard's snapshot changes, each warning and fatal code, and a real drop in listings |
| [5.2.6 Blizzard's refresh schedule](5.2.6-refresh-schedule.md) | the usual refresh time, a move of the schedule and the refresh probe |
| [5.2.7 Ad hoc analysis](5.2.7-ad-hoc-analysis.md) | the copy of the catalog an ad hoc session reads, and the bounds the session runs under |
| [5.2.8 The daily run](5.2.8-the-daily-run.md) | closing a day, the bucket's failures, clearing stale files and the daily deadline |
| [5.2.9 Crafting margins](5.2.9-crafting-margins.md) | what an item costs to make, and what making it earns |
| [5.2.10 Recipes and owner inputs](5.2.10-recipes-and-owner-inputs.md) | exporting the game's recipes, importing them, and setting what only the owner knows |

## 5.3 Development and operation

These documents say how Dark Portal is built, run and shipped:

| Document | Covers |
| --- | --- |
| [5.3.2 Operating](5.3.2-operating.md) | what a host holds, preparing a host, the `.env`, the secrets, the bucket's access, a failed job, an ad hoc session, importing recipes and setting inputs, job timings and `dp-run`'s exit statuses |
| [5.3.3 Building, releasing and deploying](5.3.3-building-releasing-and-deploying.md) | what to type to build, release and deploy with Turpin, what each of Turpin's exits means and how to recover a failed first deploy |
| [5.3.7 How building, releasing and deploying work](5.3.7-how-building-releasing-and-deploying-work.md) | where each part runs, the profile, a deploy on the host, the hooks, rollback, the host files, how a job learns its image and the deploy window |

## 5.4 Reference

These documents list every setting, file and type:

| Document | Covers |
| --- | --- |
| [5.4.1 Configuration](5.4.1-configuration.md) | every setting |
| [5.4.2 Storage schema](5.4.2-storage-schema.md) | every file and table |
| [5.4.5 Data dictionary](5.4.5-data-dictionary.md) | every type and column |
