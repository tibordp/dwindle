# The toolchain the kernel's modules are built with: stock's are from GCC 4.9.1.
FROM --platform=linux/amd64 ubuntu:16.04
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends gcc-4.9-arm-linux-gnueabi binutils-arm-linux-gnueabi gcc make patch perl libc6-dev file bzip2 lzop bc && ln -s /usr/bin/arm-linux-gnueabi-gcc-4.9 /usr/local/bin/arm-linux-gnueabi-gcc
ENV ARCH=arm CROSS_COMPILE=arm-linux-gnueabi-
