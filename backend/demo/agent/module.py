"""{{title}}."""
from fastapi import APIRouter, HTTPException

router = APIRouter(prefix="/{{module}}")
PAGE = 50


@router.get("/")
def listed(page: int = 0):
    """Newest first, one page at a time."""
    if page < 0:
        raise HTTPException(422, "There is no page before the first one.")
    rows = load(page * PAGE, PAGE)
    return {"rows": rows, "more": len(rows) == PAGE}


def load(start, count):
    return []
