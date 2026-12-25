FROM labelize-printer-build
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    cups cups-client cups-filters policykit-1 xdg-desktop-portal xdg-desktop-portal-gtk \
    dbus-daemon mesa-vulkan-drivers fonts-noto-cjk openbox weston x11-utils libxtst6 xvfb \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
