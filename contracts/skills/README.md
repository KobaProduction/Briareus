# Skills Manager wire contract

Typed reader DTOs used by Control Panel API and Skills Manager Hand. This
library contains no database, network client, execution or approval policy.
Imported instructions are data. Approval and durable state belong to Control
Panel API; the public Hand exposes only active, enabled, authorized reads.
