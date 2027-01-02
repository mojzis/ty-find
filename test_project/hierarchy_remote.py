"""A subclass in another file, through an aliased import."""

from hierarchy import Vehicle as Base


class Tram(Base):
    """A subclass that a search for `Vehicle)` does not find."""
