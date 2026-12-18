# Dark Portal docs

The documentation for Dark Portal, numbered in its range, `5.x.y`, of the
programme-wide numbering
([1.5](https://github.com/delphside/programme/blob/main/docs/1.5-writing-documents.md#each-range-covers-one-scope)).

## 5.1 Overview

| Document | Covers |
| --- | --- |
| [5.1.0 Requirements](5.1.0-requirements.md) | what Dark Portal must do, numbered |
| [5.1.1 Architecture](5.1.1-architecture.md) | its parts, where they run and the hourly run |
| [5.1.3 Technology decisions](5.1.3-technology-decisions.md) | what it is built with, and why |

## 5.2 Functional design

| Document | Covers |
| --- | --- |
| [5.2.1 Collection](5.2.1-collection.md) | fetching snapshots and item data into bronze |
| [5.2.2 Listing lifecycle and events](5.2.2-listing-lifecycle-and-events.md) | turning snapshots into events |
| [5.2.3 Consumable profiles](5.2.3-consumable-profiles.md) | what a commodity's profile shows |

## 5.3 Development and operation

| Document | Covers |
| --- | --- |
| [5.3.2 Operating](5.3.2-operating.md) | installing the units, the `.env`, the secrets and the bucket's access |
| [5.3.3 Building, releasing and deploying](5.3.3-building-releasing-and-deploying.md) | what to type to build, release and deploy with Turpin, and what each exit means |
| [5.3.4 Production environment and operations](5.3.4-production-environment.md) | how the hosts run: memory, what is killed first and the alarms |
| [5.3.7 How building, releasing and deploying work](5.3.7-how-building-releasing-and-deploying-work.md) | the profile, a deploy on the host, the hooks, rollback and the deploy window |

## 5.4 Reference

| Document | Covers |
| --- | --- |
| [5.4.1 Configuration](5.4.1-configuration.md) | every setting |
| [5.4.2 Storage schema](5.4.2-storage-schema.md) | every file and table |
| [5.4.5 Data dictionary](5.4.5-data-dictionary.md) | every type and column |
