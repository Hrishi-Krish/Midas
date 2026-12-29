# {{title}}

## Why

People ask for this often, and today they work around it by hand.

## What it does

{{features}}

## Screens

{{screens}}

## Not in this version

| Idea | Why later |
|---|---|
| Filters | There are few rows at first |
| Sharing | It needs roles first |

## Data

One new table. Nothing existing changes.

```python
class Item(Base):
    id: int
    title: str
```

## Risks

The list can grow, so it loads fifty rows at a time.
