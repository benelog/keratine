# example-todo's binary in the image that #56 and #67 mounted it into; the binary links glibc dynamically.
FROM ubuntu:24.04
COPY todo /app/todo
WORKDIR /app
ENTRYPOINT ["/app/todo"]
