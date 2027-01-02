"""A class hierarchy several levels deep, with two diamonds."""


class Vehicle:
    """Root of the hierarchy."""


class LandVehicle(Vehicle):
    """Direct subclass."""


class WaterVehicle(Vehicle):
    """Direct subclass."""


class Amphibious(LandVehicle, WaterVehicle):
    """Reached through both of its bases."""


class Hovercraft(Amphibious):
    """Third level."""


class Rover(LandVehicle, Vehicle):
    """Inherits from Vehicle both directly and through LandVehicle."""


class MarsRover(Rover):
    """Third level, below a class that is met twice."""
