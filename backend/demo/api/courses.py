COURSES = []


def find(course_id):
    return next((c for c in COURSES if c["id"] == course_id), None)
